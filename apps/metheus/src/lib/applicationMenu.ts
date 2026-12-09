import type { ApplicationMenuLabels } from "./generated/bindings.ts";
import { translate } from "./i18n/catalogs.ts";
import type { Locale } from "./i18n/locale.ts";

export function applicationMenuLabels(locale: Locale): ApplicationMenuLabels {
  return {
    application: translate(locale, "native.menu.application"),
    about: translate(locale, "native.menu.about"),
    checkForUpdates: translate(locale, "native.menu.checkForUpdates"),
    services: translate(locale, "native.menu.services"),
    hide: translate(locale, "native.menu.hide"),
    hideOthers: translate(locale, "native.menu.hideOthers"),
    quit: translate(locale, "native.menu.quit"),
    file: translate(locale, "native.menu.file"),
    closeWindow: translate(locale, "native.menu.closeWindow"),
    edit: translate(locale, "native.menu.edit"),
    undo: translate(locale, "native.menu.undo"),
    redo: translate(locale, "native.menu.redo"),
    cut: translate(locale, "native.menu.cut"),
    copy: translate(locale, "native.menu.copy"),
    paste: translate(locale, "native.menu.paste"),
    selectAll: translate(locale, "native.menu.selectAll"),
    view: translate(locale, "native.menu.view"),
    fullscreen: translate(locale, "native.menu.fullscreen"),
    window: translate(locale, "native.menu.window"),
    minimize: translate(locale, "native.menu.minimize"),
    zoom: translate(locale, "native.menu.zoom"),
    help: translate(locale, "native.menu.help"),
  };
}
