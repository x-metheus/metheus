import type { Locale } from "./i18n/locale.ts";

// Compare calendar dates, not elapsed hours. The Daemon has already applied
// the saved or host offset at each instant, which can differ within a week.
export function libraryDay(now: string, created: string) {
  const days = (Date.parse(now.slice(0, 10)) - Date.parse(created.slice(0, 10))) / 86_400_000;
  return days <= 0 ? "today" : days <= 7 ? "week" : "older";
}

export function libraryTimestamp(locale: Locale, created: string) {
  // Format the supplied wall clock without converting to the desktop's zone.
  const wallClock = new Date(`${created.slice(0, 16)}Z`);
  return wallClock.toLocaleString(locale, { timeZone: "UTC", month: "short", day: "numeric", hour: "numeric", minute: "2-digit" });
}
