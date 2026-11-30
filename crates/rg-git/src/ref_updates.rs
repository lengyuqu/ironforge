//! Keep writes that announce pushes and their background hooks in ref-update order.

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, Weak};

use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};
use tokio::task::JoinHandle;

type HookTail = Option<JoinHandle<()>>;
type RepositoryUpdates = AsyncMutex<HookTail>;
static REPOSITORIES: LazyLock<Mutex<HashMap<PathBuf, Weak<RepositoryUpdates>>>> =
    LazyLock::new(Mutex::default);

/// Hold this from before the ref write until its hook is queued. Pack transfer
/// and hook execution can both proceed without holding the write guard.
pub struct RefUpdateGuard(OwnedMutexGuard<HookTail>);

impl RefUpdateGuard {
    pub async fn acquire(path: &Path) -> Self {
        let key = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let repository = {
            let mut repositories = REPOSITORIES.lock().unwrap_or_else(|e| e.into_inner());
            repositories.retain(|_, repository| repository.strong_count() != 0);
            if let Some(repository) = repositories.get(&key).and_then(Weak::upgrade) {
                repository
            } else {
                let repository = Arc::new(RepositoryUpdates::default());
                repositories.insert(key, Arc::downgrade(&repository));
                repository
            }
        };
        Self(repository.lock_owned().await)
    }

    /// Run the hook after the preceding one, without delaying the next write.
    pub fn enqueue(&mut self, hook: impl Future<Output = ()> + Send + 'static) {
        let previous = self.0.take();
        // Keep the slot discoverable while this hook runs, even if there are no
        // clients in the write section. An idle slot drops when its task ends.
        let repository = Arc::clone(OwnedMutexGuard::mutex(&self.0));
        *self.0 = Some(tokio::spawn(async move {
            let _repository = repository;
            if let Some(previous) = previous {
                if let Err(error) = previous.await {
                    tracing::warn!(%error, "previous post-push hook did not finish");
                }
            }
            hook.await;
        }));
    }
}
