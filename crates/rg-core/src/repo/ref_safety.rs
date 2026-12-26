//! Serializes repository reference-dependent operations in the supported
//! single-instance deployment. Acquire multiple repositories in ID order.
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, Weak};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

static LOCKS: LazyLock<Mutex<HashMap<i64, Weak<AsyncMutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub async fn lock_repositories(ids: &[i64]) -> Vec<OwnedMutexGuard<()>> {
    lock_repositories_with_contention(ids).await.0
}

/// Also report whether any lock was already held. Importers without access to
/// local refs can then fail closed instead of importing an open PR against a
/// branch that may just have been deleted.
pub async fn lock_repositories_with_contention(ids: &[i64]) -> (Vec<OwnedMutexGuard<()>>, bool) {
    let mut ids = ids.to_vec();
    ids.sort_unstable();
    ids.dedup();
    let locks: Vec<_> = {
        let mut table = LOCKS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        table.retain(|_, value| value.strong_count() > 0);
        ids.into_iter()
            .map(|id| {
                if let Some(lock) = table.get(&id).and_then(Weak::upgrade) {
                    lock
                } else {
                    let lock = Arc::new(AsyncMutex::new(()));
                    table.insert(id, Arc::downgrade(&lock));
                    lock
                }
            })
            .collect()
    };
    let mut guards = Vec::with_capacity(locks.len());
    let mut contended = false;
    for lock in locks {
        match lock.clone().try_lock_owned() {
            Ok(guard) => guards.push(guard),
            Err(_) => {
                contended = true;
                guards.push(lock.lock_owned().await);
            }
        }
    }
    (guards, contended)
}

#[cfg(test)]
mod tests {
    use super::{lock_repositories, lock_repositories_with_contention};
    use std::time::Duration;

    #[tokio::test]
    async fn opposite_repository_orders_do_not_deadlock() {
        let a = async {
            let _guard = lock_repositories(&[900001, 900002]).await;
            tokio::task::yield_now().await;
        };
        let b = async {
            let _guard = lock_repositories(&[900002, 900001]).await;
            tokio::task::yield_now().await;
        };
        tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(a, b);
        })
        .await
        .expect("ordered locks finish");
    }

    #[tokio::test]
    async fn reports_contention_for_import_recovery() {
        let held = lock_repositories(&[900003]).await;
        let (started, ready) = tokio::sync::oneshot::channel();
        let waiter = tokio::spawn(async {
            let _ = started.send(());
            lock_repositories_with_contention(&[900003]).await.1
        });
        ready.await.unwrap();
        drop(held);
        assert!(waiter.await.unwrap());
    }
}
