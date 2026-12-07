function installNativeShell(initial) {
  if (typeof window.__TAURI_INTERNALS__?.invoke !== "function") return;
  const invoke = (command, args) => window.__TAURI_INTERNALS__.invoke(command, args);
  let connection = initial.connection;
  let pending = initial.pairing;
  const listeners = new Set();
  const protocol = { version: initial.protocolVersion, header: initial.protocolVersionHeader };
  async function receivePairing() {
    const request = await invoke("take_pairing_request");
    if (!request) return;
    if (listeners.size === 0) pending = request;
    else for (const listener of listeners) listener(request);
  }
  window.addEventListener("metheus-pair", () => { void receivePairing(); });

  window.__METHEUS_SHELL__ = {
    protocol,
    preferredLanguages: initial.preferredLanguages,
    setDesktopToolsEnabled: enabled => invoke("set_desktop_tools_enabled", { enabled }),
    service: {
      baseUrl: () => connection?.baseUrl ?? initial.revoked ?? initial.localDaemon.baseUrl,
      deviceToken: () => connection?.token,
      status: () => ({ error: initial.error ?? undefined, revoked: Boolean(initial.revoked) }),
      certificateUntrusted: origin => invoke("certificate_untrusted", { origin }),
      pair: (baseUrl, code) => invoke("pair_remote_connection", { baseUrl, code }),
      async store(baseUrl, token) {
        if (initial.error) throw new Error(initial.error);
        await invoke("store_connection", { baseUrl, token });
        connection = { baseUrl, token };
      },
      async clear(revoked) {
        await invoke("clear_connection", revoked === undefined ? undefined : { revoked });
        connection = null;
      },
    },
    agentDaemon: {
      baseUrl: initial.localDaemon.baseUrl,
      autostart: initial.localDaemon.autostart,
      paired: initial.localDaemon.paired,
      ensure: (initialize, retry) => invoke("ensure_local_daemon", retry === undefined ? { initialize } : { initialize, retry }),
      setAutostart: enabled => invoke("set_daemon_autostart", { enabled }),
      pairingCode: () => invoke("local_daemon_pairing_code"),
      pair: (baseUrl, code, localInstanceId) => invoke("pair_local_connection", { baseUrl, code, localInstanceId }),
    },
    pairing: {
      onRequest(listener) {
        listeners.add(listener);
        void receivePairing();
        queueMicrotask(() => {
          if (!pending || !listeners.has(listener)) return;
          const request = pending;
          pending = null;
          listener(request);
        });
        return () => listeners.delete(listener);
      },
    },
    browser: { async open(value) {
      if (new URL(value).searchParams.has("access_token")) throw new Error("An authenticated Service link cannot be opened in the system browser.");
      await invoke("open_browser", { value });
    } },
    mcpOAuth: {
      prepare: () => invoke("prepare_mcp_oauth_callback"),
      receive: id => invoke("receive_mcp_oauth_callback", { id }),
      cancel: id => invoke("cancel_mcp_oauth_callback", { id }),
    },
    notifications: {
      show: ({ botName, kind, bot, requestId, toolId, summary }) => invoke("show_device_notification", {
        botName, kind, ...(summary === undefined ? {} : { summary }), target: bot && (requestId || toolId)
          ? { bot, requestId: requestId ?? null, toolId: toolId ?? null } : null,
      }),
      onOpen(listener) {
        const receive = event => listener(event.detail);
        window.addEventListener("metheus-notification-open", receive);
        return () => window.removeEventListener("metheus-notification-open", receive);
      },
    },
    attachments: { async save(value, filename) {
      const url = new URL(value, connection?.baseUrl ?? initial.localDaemon.baseUrl);
      const allowedPath = /^\/bots\/[0-9a-f-]{36}\/attachments\/[0-9a-f-]{36}$/;
      if (!connection?.token || url.origin !== connection.baseUrl || !allowedPath.test(url.pathname) || url.search || url.hash || url.username || url.password) {
        throw new Error("Attachments must come from the paired Service.");
      }
      const response = await window.fetch(url.href, {
        headers: { authorization: `Bearer ${connection.token}`, [protocol.header]: String(protocol.version) },
        redirect: "error",
        cache: "no-store",
      });
      if (response.status === 409) {
        const problem = await response.json().catch(() => null);
        if (problem?.code === "protocol_version_mismatch" && Number.isInteger(problem.protocolVersion)) {
          throw { code: problem.code, protocolVersion: problem.protocolVersion, baseUrl: url.origin };
        }
      }
      if (!response.ok) throw new Error("The attachment could not be downloaded. Check the Service connection and try again.");
      return invoke("save_attachment", { filename, bytes: Array.from(new Uint8Array(await response.arrayBuffer())) });
    }, saveRemoteImage: (url, name) => invoke("save_remote_image", { url, name }) },
    updates: {
      async check() {
        const version = await invoke("check_update");
        return version ? { available: true, version } : { available: false };
      },
      download: () => invoke("install_update"),
      restart: () => invoke("restart_app"),
    },
  };
}
