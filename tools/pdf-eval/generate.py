"""Rebuild the synthetic PDFs only. The regression tests need no Python or system fonts."""

import json
from pathlib import Path

import cairo
import gi

gi.require_version("Pango", "1.0")
gi.require_version("PangoCairo", "1.0")
from gi.repository import Pango, PangoCairo

FIXTURES = Path(__file__).resolve().parents[2] / "crates/daemon-core/tests/fixtures/pdf"


def draw(context, text, x, y, region="JP"):
    layout = PangoCairo.create_layout(context)
    layout.set_font_description(Pango.FontDescription(f"Noto Sans CJK {region} 13"))
    layout.set_text(text)
    assert layout.get_unknown_glyphs_count() == 0
    assert x + layout.get_pixel_size()[0] < 600
    context.move_to(x, y)
    PangoCairo.show_layout(context, layout)


def receipt():
    # The receipt's content exists only as pixels, even on the mixed pages.
    image = cairo.ImageSurface(cairo.FORMAT_RGB24, 480, 240)
    ctx = cairo.Context(image)
    ctx.set_source_rgb(0.94, 0.94, 0.94)
    ctx.paint()
    ctx.set_source_rgb(0, 0, 0)
    ctx.rectangle(12, 12, 456, 216)
    ctx.stroke()
    draw(ctx, "收款凭证　銀行振込　Payment receipt", 30, 35)
    draw(ctx, "Received 2026-05-14", 30, 95)
    draw(ctx, "Total CNY 12,000.00", 30, 155)
    return image


for doc in json.loads((FIXTURES / "pages.json").read_text()):
    if doc["file"] == "word.pdf":
        continue
    surface = cairo.PDFSurface(FIXTURES / doc["file"], 600, 800)
    surface.set_metadata(cairo.PDF_METADATA_CREATE_DATE, "2026-05-14T00:00:00Z")
    context = cairo.Context(surface)
    for page in doc["pages"]:
        context.set_source_rgb(0, 0, 0)
        lines = page["lines"]
        if doc["file"] == "columns.pdf":
            # Paint aligned rows, so replaying the content stream interleaves columns.
            for row in range(3):
                draw(context, lines[row], 30, 70 + 32 * row)
                draw(context, lines[row + 3], 340, 70 + 32 * row)
        else:
            region = {1: "SC", 3: "TC"}.get(page["number"], "JP")
            for row, line in enumerate(lines):
                draw(context, line, 48, 70 + 42 * row, region)
        if page["image"]:
            context.set_source_surface(receipt(), 60, 340)
            context.paint()
        context.show_page()
    surface.finish()
