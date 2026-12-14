"""Disposable loopback fixture for scripted Core cases. Host tools default off."""

from contextlib import contextmanager
from pathlib import Path
import tempfile
import threading
from types import SimpleNamespace

from workload import LIMITS, memory_fixture


@contextmanager
def serving(provider):
    provider.stopped = False
    thread = threading.Thread(target=provider.serve_forever, args=(0.02,), daemon=True)
    thread.start()
    try:
        yield provider
    finally:
        provider.shutdown()
        provider.server_close()
        thread.join(timeout=5)
        provider.stopped = not thread.is_alive()


@contextmanager
def session(daemon, record, respond, *, metadata=None, policy=None, observe_request=None, endpoint=None):
    """Yield the legacy HTTP helpers, loopback URL, temporary settings key and Daemon Home."""
    with fixture(daemon, record, respond, metadata=metadata, policy=policy,
                 observe_request=observe_request, endpoint=endpoint) as start:
        with start() as instance:
            yield instance


@contextmanager
def fixture(daemon, record, respond, *, metadata=None, policy=None, observe_request=None, endpoint=None, workspace=False):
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
    if endpoint is None:
        workload = {"model": "scripted-model", "advertised_model_metadata": metadata or {"scripted-model": LIMITS}}
        servers = serving(api.Provider(cfg, workload, "\x00", observe_request, scripted_reply=respond))
    else:
        if metadata is not None or observe_request is not None:
            raise ValueError("the controlled endpoint owns model metadata and request observations")
        servers = endpoint.serve(respond, record)
    home = provider = None
    stopped = False

    def observe(kind, value):
        nonlocal stopped
        if kind == "daemon_stopped":
            stopped = value

    try:
        with servers as provider, tempfile.TemporaryDirectory(prefix="metheus-core-") as tmp:
            home = Path(tmp).resolve()

            @contextmanager
            def start():
                nonlocal stopped
                resume, stopped = stopped, False
                with api.daemon(cfg, provider.workload, provider, home, observe=observe,
                                resume=resume, workspace=workspace) as (base, key, root):
                    yield api, base, key, root

            yield start
    finally:
        removed = home is not None and not home.exists()
        closed = provider is not None and provider.stopped
        record("cleanup", "session", daemon_stopped=stopped, provider_stopped=closed,
               home_removed=removed, verified=stopped and removed and closed)
