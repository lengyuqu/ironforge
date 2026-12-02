from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from pathlib import Path
from statistics import median
import hashlib
import http.client
import json
import os
import secrets
import struct
import subprocess
import sys
import threading
import time

ROOT = Path(sys.argv[1]).resolve()
FIXTURE = ROOT / "fixture" / "source.git"
REV = "c7be6f2f53ffd7f32fe2ba0202381b3d501467e9"
IMAGES = {"fat": "ironforge:ci-cache-local", "thin": "ironforge:ci-cache-thin"}
VOLUME = "ironforge-thinlto-bench-" + ROOT.name.split(".")[-1].lower()
ENV = dict(os.environ, IRONFORGE_JWT_SECRET=secrets.token_hex(32))
OWNER = "lto-bench"
REPO = "large-fixture"
API = f"/api/v1/repos/{OWNER}/{REPO}/log?ref=main&limit=100"
GIT = f"/git/{OWNER}/{REPO}.git/git-upload-pack"
SAMPLES = ROOT / "runtime-samples.jsonl"

def cmd(*args, env=None):
    return subprocess.check_output(args, env=env, text=True).strip()

def request(port, method, path, data=None, token=None):
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=15)
    headers = {}
    if data is not None:
        headers["Content-Type"] = "application/json"
    if token:
        headers["Authorization"] = "Bearer " + token
    try:
        connection.request(method, path, None if data is None else json.dumps(data), headers)
        response = connection.getresponse()
        body = response.read()
        if response.status >= 300:
            raise RuntimeError(f"{method} {path} returned {response.status}: {body[:200]!r}")
        return json.loads(body)
    finally:
        connection.close()

@contextmanager
def server(profile):
    container = cmd("docker", "run", "--detach", "--rm", "--cpus", os.environ.get("IRONFORGE_BENCH_CPUS", "8"), "--memory", "4g",
                    "--publish", "127.0.0.1::8080", "--env", "IRONFORGE_JWT_SECRET",
                    "--env", "RUST_LOG=warn", "--mount", f"source={VOLUME},target=/data",
                    IMAGES[profile], env=ENV)
    port = int(cmd("docker", "port", container, "8080/tcp").rsplit(":", 1)[1])
    try:
        for attempt in range(80):
            try:
                ready = request(port, "GET", "/health")
                assert ready["status"] == "ok"
                break
            except (OSError, http.client.HTTPException, RuntimeError):
                time.sleep(0.25)
        else:
            raise RuntimeError("benchmark server did not become ready")
        yield container, port
    finally:
        cmd("docker", "stop", "--time", "3", container)

def process_memory(container):
    status = cmd("docker", "exec", container, "cat", "/proc/1/status")
    fields = {}
    for line in status.splitlines():
        key, _, value = line.partition(":")
        if key in {"VmHWM", "VmRSS"}:
            size, units = value.split()
            assert units == "kB"
            fields[key] = int(size) * 1024
    assert set(fields) == {"VmHWM", "VmRSS"}
    return fields

def verify_image(port, token):
    capabilities = request(port, "GET", "/api/v1/collaboration/capabilities", token=token)
    assert capabilities["build_commit"] == REV
    assert not capabilities["build_dirty"]

def seed():
    cmd("docker", "volume", "create", VOLUME)
    password = "TestX6!" + secrets.token_hex(16)
    with server("fat") as (container, port):
        account = request(port, "POST", "/api/v1/users/register",
                          {"username": OWNER, "email": "lto-bench@example.invalid", "password": password})
        token = account["token"]
        verify_image(port, token)
        request(port, "POST", "/api/v1/repos",
                {"name": REPO, "is_private": False, "default_branch": "main"}, token)
        repository = cmd("docker", "exec", container, "find", "/data/repos", "-type", "d",
                         "-name", f"{REPO}.git")
        if not repository.startswith("/data/repos/") or "\n" in repository:
            raise RuntimeError(f"unexpected benchmark repository path {repository!r}")
        pack = list((FIXTURE / "objects" / "pack").glob("*.pack"))
        assert len(pack) == 1
        for file in (pack[0], pack[0].with_suffix(".idx")):
            cmd("docker", "cp", str(file), f"{container}:{repository}/objects/pack/")
        cmd("docker", "exec", "--user", "0", container, "chown", "ironforge:ironforge",
            f"{repository}/objects/pack/{pack[0].name}", f"{repository}/objects/pack/{pack[0].with_suffix('.idx').name}")
        tip = cmd("git", "-C", str(FIXTURE), "rev-parse", "HEAD")
        cmd("docker", "exec", container, "git", "--git-dir", repository, "update-ref", "refs/heads/main", tip)
        log = request(port, "GET", API)
        assert len(log["commits"]) == 100 and log["commit_sha"] == tip
        with pack[0].open("rb") as stream:
            magic, version, objects = struct.unpack(">4sII", stream.read(12))
        assert magic == b"PACK" and version in {2, 3}
    with server("thin") as (container, port):
        verify_image(port, request(port, "POST", "/api/v1/users/login",
                                   {"login": OWNER, "password": password})["token"])
        log = request(port, "GET", API)
        assert len(log["commits"]) == 100 and log["commit_sha"] == tip
    print(f"Seeded repo tip {tip}, {objects} packed objects", flush=True)
    return tip, objects

def packet(value):
    encoded = value.encode("ascii")
    return f"{4 + len(encoded):04x}".encode("ascii") + encoded

def fetch_pack(port, tip, expected_objects):
    body = packet("command=fetch\n") + b"0001" + packet("ofs-delta\n")
    body += packet("no-progress\n") + packet(f"want {tip}\n") + packet("done\n") + b"0000"
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=180)
    try:
        connection.request("POST", GIT, body, {"Git-Protocol": "version=2",
                           "Content-Type": "application/x-git-upload-pack-request"})
        response = connection.getresponse()
        if response.status != 200:
            raise RuntimeError(f"git fetch returned {response.status}: {response.read(300)!r}")
        digest = hashlib.sha1()
        tail = b""
        first = b""
        total = 0
        while True:
            header = response.read(4)
            if not header:
                break
            assert len(header) == 4
            size = int(header, 16)
            if size < 4:
                continue
            payload = response.read(size - 4)
            assert len(payload) == size - 4
            if payload[:1] == b"\x03":
                raise RuntimeError(f"fatal git sideband: {payload!r}")
            if payload[:1] != b"\x01":
                continue
            data = payload[1:]
            if len(first) < 12:
                first = (first + data)[:12]
            total += len(data)
            piece = tail + data
            digest.update(piece[:-20])
            tail = piece[-20:]
        magic, version, objects = struct.unpack(">4sII", first)
        assert magic == b"PACK" and version in {2, 3} and objects == expected_objects, (magic, version, objects, expected_objects)
        assert digest.digest() == tail
        return total
    finally:
        connection.close()

def api_load(port, duration, workers):
    barrier = threading.Barrier(workers + 1)
    timing = {}

    def reader():
        connection = http.client.HTTPConnection("127.0.0.1", port, timeout=40)
        samples = []
        try:
            barrier.wait()
            while time.perf_counter() < timing["end"]:
                start = time.perf_counter()
                connection.request("GET", API)
                response = connection.getresponse()
                size = len(response.read())
                if response.status != 200 or size <= 100:
                    raise RuntimeError(f"commit log response {response.status}, {size} bytes")
                samples.append(time.perf_counter() - start)
        finally:
            connection.close()
        return samples

    with ThreadPoolExecutor(max_workers=workers) as pool:
        futures = [pool.submit(reader) for _ in range(workers)]
        before = time.perf_counter()
        timing["end"] = before + duration
        barrier.wait()
        samples = sorted(item for future in futures for item in future.result())
        elapsed = time.perf_counter() - before
    return {"requests": len(samples), "seconds": elapsed, "requests_per_second": len(samples) / elapsed,
            "p95_ms": samples[int(0.95 * (len(samples) - 1))] * 1000}

def measure(profile, mode, iteration, tip, objects):
    with server(profile) as (container, port):
        # Same database and pack, fresh process. Warm the read path equally.
        request(port, "GET", API)
        rss = process_memory(container)["VmRSS"]
        if mode == "log":
            api_load(port, 1.0, 16)
            sample = api_load(port, 10.0, 16)
        else:
            workers = 1 if mode == "git1" else 3
            with ThreadPoolExecutor(max_workers=workers) as pool:
                start = time.perf_counter()
                payloads = list(pool.map(lambda _: fetch_pack(port, tip, objects), range(workers)))
                elapsed = time.perf_counter() - start
            sample = {"bytes": sum(payloads), "seconds": elapsed, "mib_per_second": sum(payloads) / 1048576 / elapsed}
        sample.update(profile=profile, mode=mode, iteration=iteration, idle_rss=rss,
                      peak_rss=process_memory(container)["VmHWM"],
                      peak_cgroup=int(cmd("docker", "exec", container, "cat", "/sys/fs/cgroup/memory.peak")))
    with SAMPLES.open("a") as output:
        output.write(json.dumps(sample) + "\n")
    print(json.dumps(sample), flush=True)

def main():
    tip, objects = seed()
    # Discard a single fetch for each build to warm pack pages and test the client.
    for profile in ("fat", "thin"):
        with server(profile) as (_, port):
            size = fetch_pack(port, tip, objects)
            print(f"{profile} warmup payload {size} bytes", flush=True)
    for mode, pairs in (("log", 5), ("git1", 3), ("git3", 5)):
        for iteration in range(1, pairs + 1):
            order = ("fat", "thin") if iteration % 2 else ("thin", "fat")
            for profile in order:
                measure(profile, mode, iteration, tip, objects)
    samples = [json.loads(line) for line in SAMPLES.read_text().splitlines()]
    for mode in ("log", "git1", "git3"):
        metric = "requests_per_second" if mode == "log" else "mib_per_second"
        for profile in IMAGES:
            results = [row for row in samples if row["profile"] == profile and row["mode"] == mode]
            print(json.dumps({"mode": mode, "profile": profile,
                              "throughput": median(row[metric] for row in results), "metric": metric,
                              "median_peak_rss_mib": median(row["peak_rss"] for row in results) / 1048576,
                              "max_peak_rss_mib": max(row["peak_rss"] for row in results) / 1048576,
                              "median_peak_cgroup_mib": median(row["peak_cgroup"] for row in results) / 1048576,
                              "max_peak_cgroup_mib": max(row["peak_cgroup"] for row in results) / 1048576}),
                  flush=True)

if __name__ == "__main__":
    main()
