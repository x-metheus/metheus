import { useState } from "react";
import { Button } from "@/components/ui/button";
import { MetheusLogo, type LogoMotion } from "../../metheus/src/components/MetheusLogo";

export function BrandPreview() {
  const [cue, setCue] = useState<{ motion: LogoMotion; replay: number }>({ motion: "still", replay: 0 });
  const play = (motion: LogoMotion) => setCue(previous => ({ motion, replay: previous.replay + 1 }));
  return (
    <section aria-label="Metheus logo" className="flex flex-col items-center gap-3 border-b p-5">
      <h2 className="self-start font-semibold">Metheus logo</h2>
      <MetheusLogo className="size-24" {...cue} />
      <div className="grid w-full max-w-72 grid-cols-2 gap-1.5">
        <Button size="sm" variant="outline" onClick={() => play("entrance")}>Entrance</Button>
        <Button size="sm" variant="outline" onClick={() => play("focus")}>Focus</Button>
        <Button size="sm" variant="outline" onClick={() => play("still")}>Still</Button>
        <Button size="sm" variant="outline" aria-pressed={cue.motion === "connecting"}
          onClick={() => play(cue.motion === "connecting" ? "still" : "connecting")}>Connecting</Button>
      </div>
    </section>
  );
}
