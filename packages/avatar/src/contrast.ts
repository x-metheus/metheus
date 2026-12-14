export const hexColor = /^#[0-9a-fA-F]{6}$/;

function luminance(hex: string) {
  function linearChannel(index: number) {
    const channel = Number.parseInt(hex.slice(index, index + 2), 16) / 255;
    return channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4;
  }
  return linearChannel(1) * 0.2126 + linearChannel(3) * 0.7152 + linearChannel(5) * 0.0722;
}

/** WCAG non-text contrast for features against their immediate backing. */
export function contrastErrors(palette: string, colors: Record<string, string>, pairs: [string, string][]) {
  const errors: string[] = [];
  for (const [feature, backing] of pairs) {
    if (!colors[feature] || !colors[backing]) {
      errors.push(`${palette} needs ${feature} and ${backing} for contrast checks`);
      continue;
    }
    const a = luminance(colors[feature]);
    const b = luminance(colors[backing]);
    const ratio = (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05);
    if (ratio < 3) {
      errors.push(`${palette} has insufficient contrast between ${feature} and ${backing}. Choose colors at least 3:1 apart.`);
    }
  }
  return errors;
}
