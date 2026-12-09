export function nativeDefaults(command: string): null {
  switch (command) {
    case "set_automatic_update_checks":
    case "set_native_display_language":
    case "set_desktop_tools_enabled":
    case "set_application_menu_labels":
    case "pending_pairing_request":
    case "register_daemon_request":
    case "cancel_daemon_request":
    case "acknowledge_daemon_stream": return null;
    default: throw new Error(`Unexpected native command ${command}`);
  }
}
