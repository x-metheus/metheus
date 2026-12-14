import { Eye, EyeOff, Image } from "lucide-react";
import { Button } from "@/components/ui/button";
import { useControls } from "./controls";

export function Playback() {
  const { controls: { visible }, update } = useControls();
  const Icon = visible ? EyeOff : Eye;
  return (
    <section aria-label="Playback" className="flex items-center justify-between gap-2 border-t bg-background px-4 py-3">
      <span className="flex items-center gap-2 text-muted-foreground"><Image className="size-4" />Still frame</span>
      <Button variant="outline" size="sm" onClick={() => update({ visible: !visible })}>
        <Icon data-icon="inline-start" />{visible ? "Hide" : "Show"} preview
      </Button>
    </section>
  );
}
