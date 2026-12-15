import { existsSync, readFileSync } from "node:fs";
import { icons as logos, type IconifyJSON } from "@iconify-json/logos";
import { icons as simpleIcons } from "@iconify-json/simple-icons";
import brands from "simple-icons/icons.json" with { type: "json" };
import catalog from "../../../crates/daemon-core/src/mcp/mcpCatalog.json" with { type: "json" };

// Only this build module reads icon sets. The client receives the catalog subset.
const aliases = new Map([
  ["gmail", "google-gmail"],
  ["intercom-eu", "intercom"],
  ["workiq", "microsoft"],
]);
const colors = new Map(brands.map(brand => [brand.slug, brand.hex]));

function iconSvg(set: IconifyJSON, name: string, color?: string): string | undefined {
  const icon = set.icons[name];
  if (!icon?.body) return;
  const width = icon.width ?? set.width ?? 16;
  const height = icon.height ?? set.height ?? 16;
  // A horizontal wordmark is illegible in a 26px square (e.g. logos:hubspot).
  if (width > height * 1.6) return;
  const body = color ? icon.body.replaceAll("currentColor", `#${color}`) : icon.body;
  return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${width} ${height}">${body}</svg>`;
}

export function mcpLogoSvg(serviceId: string): string | undefined {
  const name = aliases.get(serviceId) ?? serviceId;
  const slug = name.replaceAll("-", "");
  const svg = iconSvg(logos, `${name}-icon`) ?? iconSvg(logos, name)
    ?? iconSvg(simpleIcons, slug, colors.get(slug));
  if (svg) return svg;

  // A reviewed, locally supplied provider asset is the last resort, never a remote URL.
  if (!/^[a-z0-9-]+$/.test(serviceId)) return;
  const local = new URL(`../src/assets/mcp/${serviceId}.svg`, import.meta.url);
  return existsSync(local) ? readFileSync(local, "utf8") : undefined;
}

export function catalogLogos(): Record<string, string> {
  const urls: Record<string, string> = {};
  for (const provider of Object.values(catalog)) {
    for (const { id } of Object.values(provider.services)) {
      const svg = mcpLogoSvg(id);
      if (svg) urls[id] = `data:image/svg+xml;base64,${Buffer.from(svg).toString("base64")}`;
    }
  }
  return urls;
}
