function installNativeShell(initial) {
  if (typeof window.__TAURI_INTERNALS__?.invoke !== "function") return;
  const problem = (code, message, field) => ({ code, message, ...(field ? { field } : {}) });
  const hasProblemShape = value => typeof value?.code === "string" && typeof value.message === "string";
  const isRequestOrStorageProblem = value => hasProblemShape(value) && /^(request|storage)_/.test(value.code);
  async function invoke(command, args) {
    try {
      return await window.__TAURI_INTERNALS__.invoke(command, args);
    } catch (error) {
      if (error?.code === "protocol_version_mismatch"
        || (hasProblemShape(error) && (error.code.startsWith("shell_") || error.code === "pairing_code_rejected"))
        || isRequestOrStorageProblem(error)) throw error;
      // Tauri can reject before reaching the command, for example when decoding IPC arguments.
      throw problem("shell_command_failed", `Native command failed: ${command}`);
    }
  }
  let connection = initial.connection;
  let pending = initial.pairing;
  const listeners = new Map();
  const protocol = { version: initial.protocolVersion, header: initial.protocolVersionHeader };
  async function receivePairing() {
    let request;
    try { request = await invoke("take_pairing_request"); } catch (error) {
      for (const onError of listeners.values()) onError?.(error);
      return;
    }
    if (!request) return;
    if (listeners.size === 0) pending = request;
    else for (const listener of listeners.keys()) listener(request);
  }
  window.addEventListener("metheus-pair", () => { void receivePairing(); });

  window.__METHEUS_SHELL__ = {
    protocol,
    preferredLanguages: initial.preferredLanguages,
    setDesktopToolsEnabled: enabled => invoke("set_desktop_tools_enabled", { enabled }),
    service: {
      baseUrl: () => connection?.baseUrl ?? initial.revoked ?? initial.localDaemon.baseUrl,
      paired: () => Boolean(connection),
      deviceToken: () => connection?.token,
      status: () => ({ error: initial.error ?? undefined, revoked: Boolean(initial.revoked) }),
      certificateUntrusted: origin => invoke("certificate_untrusted", { origin }),
      pair: (baseUrl, code) => invoke("pair_remote_connection", { baseUrl, code }),
      async clear(revoked, scope) {
        await invoke("clear_connection", { revoked, scope });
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
      onRequest(listener, onError) {
        listeners.set(listener, onError);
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
      let url;
      try { url = new URL(value); } catch {
        throw problem("shell_browser_url_invalid", "Invalid browser URL", "value");
      }
      if (url.searchParams.has("access_token")) {
        throw problem("shell_browser_link_authenticated", "Browser URL contains an access token", "value");
      }
      await invoke("open_browser", { value });
    } },
    mcpOAuth: {
      prepare: () => invoke("prepare_mcp_oauth_callback"),
      receive: id => invoke("receive_mcp_oauth_callback", { id }),
      cancel: id => invoke("cancel_mcp_oauth_callback", { id }),
    },
    notifications: {
      show: ({ title, body, target }) => invoke("show_device_notification", { title, body, target }),
      onOpen(listener) {
        const receive = event => listener(event.detail);
        window.addEventListener("metheus-notification-open", receive);
        return () => window.removeEventListener("metheus-notification-open", receive);
      },
    },
    applicationMenu: initial.macos ? {
      setLabels: labels => invoke("set_application_menu_labels", { labels }),
    } : undefined,
    attachments: { saveRemoteImage: (url, name) => invoke("save_remote_image", { url, name }) },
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
