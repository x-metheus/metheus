import { SVGPathData } from "svg-pathdata";
import type { AvatarPart } from "./definition";
import type { MotionMode } from "./frame";
import type { Pose } from "./motion";

// Interpolate each pixel contour from the authored smile to a level row,
// then through to a frown. Keep the edges of each individual cell straight.
function pixelMouth(path: SVGPathElement, d: string, center: number, pixel: number) {
  const { commands } = new SVGPathData(d).toAbs();
  let row = 0;
  const points = commands.flatMap(command => {
    if (command.type === SVGPathData.MOVE_TO) row = command.y + pixel / 2 - center;
    return "y" in command ? [{ command, y: command.y, row }] : [];
  });
  let previous = 1;
  return (smile: number) => {
    if (smile === previous) return;
    previous = smile;
    for (const point of points) point.command.y = point.y + point.row * (smile - 1);
    path.setAttribute("d", smile === 1 ? d : SVGPathData.encode(commands));
  };
}

export function partTransform(part: AvatarPart, pose: Pose, mode: MotionMode, unit: number) {
  const { role, body = 1, gaze = 1 } = part.motion!;
  const weight = mode === "face-only" ? 0 : body;
  const face = mode !== "body-only" && role !== "body";
  const scale = 1 + weight * (pose.scale - 1);
  const stretch = 1 + weight * (pose.stretch - 1);
  let sx = scale / stretch;
  let sy = scale * stretch;
  let x = 0;
  let y = weight * pose.lift;
  if (face) {
    x = gaze * pose.gazeX;
    y += gaze * pose.gazeY;
    if (role === "eye") sy *= Math.max(0.07, pose.eyes);
    if (role === "mouth") {
      sx *= 1 - 0.52 * pose.jaw;
      sy *= 1 + 1.15 * pose.jaw;
    }
  }
  const [cx, cy] = part.pivot;
  return `translate(${cx + x * unit} ${cy + y * unit}) rotate(${weight * pose.lean}) scale(${sx} ${sy}) translate(${-cx} ${-cy})`;
}

/** Bind once per artwork change. React owns the paths, the engine owns their motion. */
export function createPainter(svg: SVGSVGElement, parts: AvatarPart[], canvas: number) {
  const draw = parts.flatMap((part, index) => {
    if (part.fixed || !part.motion) return [];
    const node = svg.children[index];
    const { role, pixel } = part.motion;
    const morphs = role === "mouth" && pixel ? part.paths.map(({ d }, i) =>
      pixelMouth(node.children[i] as SVGPathElement, d, part.pivot[1], pixel)) : [];
    return [(pose?: Pose, mode: MotionMode = "full") => {
      if (pose) node.setAttribute("transform", partTransform(part, pose, mode, canvas / 100));
      else node.removeAttribute("transform");
      for (const morph of morphs) morph(pose && mode !== "body-only" ? pose.smile * (1 - pose.jaw) : 1);
    }];
  });
  return (pose?: Pose, mode?: MotionMode) => {
    for (const paint of draw) paint(pose, mode);
  };
}
