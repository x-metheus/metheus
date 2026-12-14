import { SVGPathData } from "svg-pathdata";
import { morphPaths, type AvatarPart } from "./definition";
import type { MotionMode } from "./frame";
import type { Sample } from "./secondary";
import { createLayout } from "./layout";

function expressionPath(path: Element, d: string, end: string) {
  const { from, to } = morphPaths(d, end);
  const commands = from.map(command => ({ ...command }));
  let previous: number | undefined;
  return (t: number) => {
    if (t === previous) return;
    previous = t;
    for (let i = 0; i < commands.length; i++) {
      // morphPaths validates the command pairs before we copy them.
      const a = from[i]!, b = to[i]!, point = commands[i]!;
      if ("x" in a && "x" in b && "x" in point) point.x = a.x + (b.x - a.x) * t;
      if ("y" in a && "y" in b && "y" in point) point.y = a.y + (b.y - a.y) * t;
      if ("x1" in a && "x1" in b && "x1" in point) {
        point.x1 = a.x1 + (b.x1 - a.x1) * t;
        point.y1 = a.y1 + (b.y1 - a.y1) * t;
      }
      if ("x2" in a && "x2" in b && "x2" in point) {
        point.x2 = a.x2 + (b.x2 - a.x2) * t;
        point.y2 = a.y2 + (b.y2 - a.y2) * t;
      }
    }
    path.setAttribute("d", t === 0 ? d : SVGPathData.encode(commands));
  };
}

/** Bind once per artwork change. React owns the paths, the engine owns their motion. */
export function createPainter(svg: SVGSVGElement, parts: AvatarPart[], canvas: number, bodyPivot?: [number, number]) {
  const layout = createLayout(parts, canvas, bodyPivot);
  const draw = parts.flatMap((part, index) => {
    if (part.fixed || (!part.parent && !part.motion && !part.spring)) return [];
    const node = svg.children[index]!;
    const morphs = part.paths.flatMap((path, i) => {
      if (!("d" in path)) return [];
      const end = path.openEye ?? path.frown;
      if (!end) return [];
      const morph = expressionPath(node.children[i]!, path.d, end);
      return [(pose?: Sample) => {
        if (!pose) morph(0);
        else if (path.openEye) morph(Math.min(1, Math.max(0, (pose.eyes - 0.9) * 2)));
        else morph((1 - pose.smile * (1 - pose.jaw)) / 2);
      }];
    });
    let transform: string | undefined;
    return [(transforms: (string | undefined)[], pose?: Sample, mode?: MotionMode) => {
      const next = transforms[index];
      if (next !== transform) {
        if (next) node.setAttribute("transform", next);
        else node.removeAttribute("transform");
        transform = next;
      }
      if (part.motion?.temporary) {
        node.setAttribute("opacity", String(pose && mode !== "body-only" ? pose.mouthOpacity : 0));
      } else if (part.motion?.fade) {
        if (pose && pose.opacity !== 1) node.setAttribute("opacity", String(pose.opacity));
        else node.removeAttribute("opacity");
      }
      for (const morph of morphs) morph(mode === "body-only" ? undefined : pose);
    }];
  });
  return (pose?: Sample, mode?: MotionMode) => {
    const transforms = layout(pose, mode);
    for (const paint of draw) paint(transforms, pose, mode);
  };
}
