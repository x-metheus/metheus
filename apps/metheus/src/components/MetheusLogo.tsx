import { Avatar, loadDefinition, resolveIdentity } from "@metheus/avatar";
import { cn } from "cn";
import artwork from "./metheus-logo.json";

const logo = loadDefinition(artwork);
const brand = resolveIdentity(logo);
const identity = { ...brand, colors: { ...brand.colors, body: "currentColor", eye: "var(--background)" } };

export type LogoMotion = "still" | keyof typeof artwork.motion.clips;

interface MetheusLogoProps {
  className?: string;
  motion?: LogoMotion;
  /** Increment to repeat a gesture without remounting the logo. */
  replay?: number;
}

/** The side mark inherits the host foreground and background in both themes. */
export function MetheusLogo({ className, motion = "still", replay = 0 }: MetheusLogoProps) {
  const clip = motion === "still" ? undefined : { name: motion, id: replay };
  return <Avatar definition={logo} identity={identity} clip={clip} className={cn("shrink-0 text-foreground", className)} />;
}
