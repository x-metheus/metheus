import { expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { MetheusLogo } from "../src/components/MetheusLogo.tsx";

test("MetheusLogo keeps the reviewed side mark and existing host sizing", () => {
  for (const className of ["size-8", "size-10"]) {
    const svg = renderToStaticMarkup(<MetheusLogo className={className} />);
    expect(svg).toContain('viewBox="88 88 848 848"');
    expect(svg).toContain('aria-hidden="true"');
    expect(svg).toContain(className);
    expect(svg).not.toContain("width=");
    expect(svg).not.toContain("height=");
    expect(svg).not.toContain("transform=");
    // Original flame and silhouette at 1d0f0c89, in paint order.
    expect(Array.from(svg.matchAll(/<path [^>]*d="([^"]+)"/g), ([, d]) => Bun.SHA256.hash(d!, "hex"))).toEqual([
      "194f87d86e80e62ff813493e3129ab5f6c45c453b5f9f3871a8d5e23592552d5",
      "f41befacec4bf9fd5f08f3c4abf29ae65002585f3f221b2502f12445a9baa261",
    ]);
    expect(svg.match(/fill="[^"]+"/g)).toEqual(['fill="#FF3301"', 'fill="currentColor"', 'fill="var(--background)"']);
    expect(svg).toContain('<circle cx="723.5" cy="649.4" r="39.6"');
  }
});
