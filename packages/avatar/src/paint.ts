import { SVGPathData } from "svg-pathdata";
import { morphPaths, type AvatarPart } from "./definition";
import type { MotionMode } from "./frame";
import type { Pose } from "./motion";

function expressionPath(path: Element, d: string, frown: string) {
  const { from, to } = morphPaths(d, frown);
  const commands = from.map(command => ({ ...command }));
  let previous: number | undefined;
  return (smile: number) => {
    if (smile === previous) return;
    previous = smile;
    const t = (1 - smile) / 2;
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
    path.setAttribute("d", smile === 1 ? d : SVGPathData.encode(commands));
  };
}

export function partTransform(part: AvatarPart, pose: Pose, mode: MotionMode, unit: number, bodyPivot?: [number, number]) {
  const { role, body = 1, gaze = 1, pulse = 0, jawScale = 0.45 } = part.motion!;
  const weight = mode === "face-only" ? 0 : body;
  const face = mode !== "body-only" && role !== "body";
  const scale = 1 + weight * (pose.scale - 1);
  const stretch = 1 + weight * (pose.stretch - 1);
  // A rigid head carries the face around a shared pivot before its local expression.
  const carrier = bodyPivot ? `translate(${bodyPivot[0]} ${bodyPivot[1] + weight * pose.lift * unit}) ` +
    `rotate(${weight * pose.lean}) scale(${scale / stretch} ${scale * stretch}) translate(${-bodyPivot[0]} ${-bodyPivot[1]}) ` : "";
  let sx = bodyPivot ? 1 : scale / stretch;
  let sy = (bodyPivot ? 1 : scale * stretch) * (1 + weight * pulse * pose.pulse);
  let x = 0;
  let y = bodyPivot ? 0 : weight * pose.lift;
  if (face) {
    x = gaze * pose.gazeX;
    y += gaze * pose.gazeY;
    if (role === "eye") sy *= Math.max(0.07, pose.eyes);
    if (role === "mouth") {
      sx *= 1 - 0.52 * pose.jaw;
      sy *= 1 + jawScale * pose.jaw;
      y += 2 * pose.jaw;
    }
  }
  const [cx, cy] = part.pivot;
  return `${carrier}translate(${cx + x * unit} ${cy + y * unit}) rotate(${bodyPivot ? 0 : weight * pose.lean}) scale(${sx} ${sy}) translate(${-cx} ${-cy})`;
}

/** Bind once per artwork change. React owns the paths, the engine owns their motion. */
export function createPainter(svg: SVGSVGElement, parts: AvatarPart[], canvas: number, bodyPivot?: [number, number]) {
  const draw = parts.flatMap((part, index) => {
    if (part.fixed || !part.motion) return [];
    const node = svg.children[index]!;
    const morphs = part.paths.flatMap((path, i) =>
      "d" in path && path.frown ? [expressionPath(node.children[i]!, path.d, path.frown)] : []);
    let transform: string | undefined;
    return [(pose?: Pose, mode: MotionMode = "full") => {
      const next = pose && partTransform(part, pose, mode, canvas / 100, bodyPivot);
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
      for (const morph of morphs) morph(pose && mode !== "body-only" ? pose.smile * (1 - pose.jaw) : 1);
    }];
  });
  return (pose?: Pose, mode?: MotionMode) => {
    for (const paint of draw) paint(pose, mode);
  };
}
