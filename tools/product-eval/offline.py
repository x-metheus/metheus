"""Disposable loopback fixture for scripted Core cases. Host tools default off."""

from contextlib import contextmanager
from pathlib import Path
import tempfile
import threading
from types import SimpleNamespace

from workload import LIMITS, memory_fixture


@contextmanager
def session(daemon, record, respond, *, metadata=None, policy=None, observe_request=None):
    """Yield the legacy HTTP helpers, loopback URL, temporary settings key and Daemon Home."""
    with fixture(daemon, record, respond, metadata=metadata, policy=policy, observe_request=observe_request) as start:
        with start() as instance:
            yield instance


@contextmanager
def fixture(daemon, record, respond, *, metadata=None, policy=None, observe_request=None, workspace=False):
    """Keep one private Home and Provider across sequential Daemon starts."""
    if workspace:
        from confined import require
        require("workspace", record)
    api = memory_fixture()
    thresholds = dict.fromkeys(api.POLICY)
    if policy:
        if policy.keys() - thresholds.keys():
            raise ValueError("unknown memory policy override")
        thresholds.update(policy)
    cfg = SimpleNamespace(mode="offline", daemon=daemon, recall_model=None, **thresholds)
    workload = {"model": "scripted-model", "advertised_model_metadata": metadata or {"scripted-model": LIMITS}}
    provider = api.Provider(cfg, workload, "\x00", observe_request, scripted_reply=respond)
    thread = threading.Thread(target=provider.serve_forever, args=(0.05,), daemon=True)
    thread.start()
    home = None
    stopped = False

    def observe(kind, value):
        nonlocal stopped
        if kind == "daemon_stopped":
            stopped = value

    try:
        with tempfile.TemporaryDirectory(prefix="metheus-core-") as tmp:
            home = Path(tmp).resolve()

            @contextmanager
            def start():
                nonlocal stopped
                resume, stopped = stopped, False
                with api.daemon(cfg, workload, provider, home, observe=observe,
                                resume=resume, workspace=workspace) as (base, key, root):
                    yield api, base, key, root

            yield start
    finally:
        provider.shutdown()
        provider.server_close()
        thread.join(timeout=5)
        removed = home is not None and not home.exists()
        record("cleanup", "session", daemon_stopped=stopped, provider_stopped=not thread.is_alive(),
               home_removed=removed, verified=stopped and removed and not thread.is_alive())
