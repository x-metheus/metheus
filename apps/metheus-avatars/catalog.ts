import { createCatalog, loadDefinition } from "@metheus/avatar";
import { catalog as builtins } from "@metheus/avatar/catalog";
import front from "./front.json";

/** Selectable Bot characters shared by the desktop and Playground. */
export const metheus = loadDefinition(front);
export const catalog = createCatalog(...builtins.values(), metheus);
