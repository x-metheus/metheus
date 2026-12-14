"""Disposable loopback fixture for scripted Core cases. Host tools default off."""

from contextlib import contextmanager, nullcontext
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
def session(daemon, record, respond, *, metadata=None, policy=None, observe_request=None, observe_stream=None,
            endpoint=None):
    """Yield the legacy HTTP helpers, loopback URL, temporary settings key and Daemon Home."""
    with fixture(daemon, record, respond, metadata=metadata, policy=policy,
                 observe_request=observe_request, observe_stream=observe_stream, endpoint=endpoint) as (start, _):
        with start() as running:
            yield running


@contextmanager
def fixture(daemon, record, respond, *, metadata=None, policy=None, observe_request=None, observe_stream=None,
            endpoint=None, workspace=False, restart=False):
    """Keep the same disposable Home and loopback peer across serial Daemon starts."""
    if workspace and endpoint is not None:
        raise ValueError("controlled endpoint does not support host tools")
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
        servers = serving(api.Provider(cfg, workload, "\x00", observe_request, scripted_reply=respond,
                                       observe_stream=observe_stream))
    else:
        if metadata is not None or observe_request is not None or observe_stream is not None:
            raise ValueError("the controlled endpoint owns model metadata and request observations")
        servers = endpoint.serve(respond, record)
    home = provider = None
    stops = []

    def observe(kind, value):
        if kind == "daemon_stopped":
            stops[-1] = value

    @contextmanager
    def start():
        if stops and not stops[-1]:
            raise RuntimeError("previous Daemon still running")
        # A notebook restart stays inside this single active lease and admission scope.
        if stops and options and not restart:
            raise RuntimeError("controlled study cannot restart a used Home")
        stops.append(False)
        with api.daemon(cfg, provider.workload, provider, home, observe=observe,
                        resume=len(stops) > 1, workspace=workspace, **options) as running:
            yield api, *running

    def switch(base, key, model):
        if model not in provider.workload.get("advertised_model_metadata", {}):
            raise ValueError("unadvertised scripted model")
        api.select_model(base, key, provider, provider.workload, model)

    try:
        with servers as provider:
            options = {}
            if hasattr(provider, "process_factory"):
                options["process_factory"] = provider.process_factory
                directory = nullcontext(provider.home)
            else:
                directory = tempfile.TemporaryDirectory(prefix="metheus-core-")
            with directory as tmp:
                home = Path(tmp).resolve()
                yield start, switch
    finally:
        stopped = bool(stops) and all(stops)
        removed = home is not None and not home.exists()
        closed = provider is not None and provider.stopped
        record("cleanup", "session", daemon_stopped=stopped, provider_stopped=closed,
               home_removed=removed, verified=stopped and removed and closed)
