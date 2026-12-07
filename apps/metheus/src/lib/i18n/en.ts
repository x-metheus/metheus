export const en = {
  "general.title": "General",
  "general.autostart": "Start the local Agent Daemon on launch",
  "general.autostartError": "Could not save the local Agent Daemon launch preference.",
  "general.appearance": "Appearance",
  "general.system": "System",
  "general.light": "Light",
  "general.dark": "Dark",
  "general.language": "Language",
  "general.systemFallback": "System ({language})",
} as const;

export type Catalog = { [Key in keyof typeof en]: string };
