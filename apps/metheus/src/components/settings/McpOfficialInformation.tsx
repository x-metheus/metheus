import { ArrowUpRightIcon } from "lucide-react";
import type { McpApp } from "../../lib/agentDaemon.ts";
import { translate } from "../../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../../lib/i18n/displayLanguage.tsx";
import { mcpCategoryLabel } from "../../lib/mcpApps.ts";

// Documentation may live on a third-party host, not the service's own website.
const websites = new Map<string, [provider: string, host: string]>([
  ["google-drive", ["Google", "drive.google.com"]],
  ["gmail", ["Google", "mail.google.com"]],
  ["google-calendar", ["Google", "calendar.google.com"]],
  ["workiq", ["Microsoft", "www.microsoft.com"]],
  ["notion", ["Notion", "www.notion.com"]],
  ["linear", ["Linear", "linear.app"]],
  ["github", ["GitHub", "github.com"]],
  ["asana", ["Asana", "asana.com"]],
  ["dropbox", ["Dropbox", "www.dropbox.com"]],
  ["hubspot", ["HubSpot", "www.hubspot.com"]],
  ["intercom", ["Intercom", "www.intercom.com"]],
  ["intercom-eu", ["Intercom", "www.intercom.com"]],
  ["miro", ["Miro", "miro.com"]],
]);

export function McpOfficialInformation({ official, openSource }: {
  official: NonNullable<McpApp["official"]>;
  openSource: (url: string) => Promise<void>;
}) {
  const { locale } = useDisplayLanguage();
  const website = websites.get(official.serviceId);

  function link(url: string, label: string) {
    return <a href={url} className="inline-flex items-center gap-1 hover:text-foreground hover:underline"
      onAuxClick={event => event.preventDefault()} onClick={event => { event.preventDefault(); void openSource(url); }}>
      {label}<ArrowUpRightIcon aria-hidden="true" className="size-3.5" />
    </a>;
  }

  return <section aria-labelledby="mcp-information" className="flex flex-col gap-2">
    <h3 id="mcp-information" className="px-3 text-xs text-muted-foreground">{translate(locale, "mcpStore.information")}</h3>
    <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-4 gap-y-3 rounded-xl border p-4 wrap-anywhere [&>dd]:text-right [&>dd]:text-muted-foreground">
      {website && <>
        <dt>{translate(locale, "mcpStore.serviceProvider")}</dt><dd>{website[0]}</dd>
        <dt>{translate(locale, "mcpStore.website")}</dt><dd>{link(`https://${website[1]}/`, website[1])}</dd>
      </>}
      <dt>{translate(locale, "mcpStore.category")}</dt><dd>{mcpCategoryLabel(locale, official.category)}</dd>
      <dt>{translate(locale, "mcpStore.documentation")}</dt>
      <dd>{link(official.documentationUrl, translate(locale, "mcpStore.officialDocumentation"))}</dd>
    </dl>
  </section>;
}
