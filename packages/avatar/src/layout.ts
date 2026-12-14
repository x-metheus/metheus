import type { AvatarPart } from "./definition";
import type { MotionMode } from "./frame";
import type { Sample } from "./secondary";
import type { Pose } from "./motion";

type Matrix = { a: number; b: number; c: number; d: number; e: number; f: number };
const identity: Matrix = { a: 1, b: 0, c: 0, d: 1, e: 0, f: 0 };

// Interpolate rotation separately so a half-following child never collapses
// when the parent's rotation reaches 180 degrees. Translation stays exact.
function inherit(m: Matrix, follow = 1) {
  if (follow === 1) return m;
  if (follow === 0) return identity;
  const angle = Math.atan2(m.b, m.a);
  const x = Math.cos(angle * (follow - 1)) * follow;
  const y = Math.sin(angle * (follow - 1)) * follow;
  const u = Math.cos(angle * follow) * (1 - follow);
  const v = Math.sin(angle * follow) * (1 - follow);
  return {
    a: x * m.a - y * m.b + u, b: y * m.a + x * m.b + v,
    c: x * m.c - y * m.d - v, d: y * m.c + x * m.d + u,
  };
}

function local(part: AvatarPart, unit: number, mode: MotionMode, pose?: Pose, bodyPivot?: [number, number]) {
  const { x = 0, y = 0, rotation = 0, scaleX = 1, scaleY = 1 } = part.initial ?? {};
  if (!pose || part.fixed || !part.motion) return { x, y, rotation, scaleX, scaleY };
  const { role, body = part.parent ? 0 : 1, gaze = 1, pulse = 0, jawScale = 0.45 } = part.motion;
  const weight = mode === "face-only" ? 0 : body;
  const scale = 1 + weight * (pose.scale - 1);
  const stretch = 1 + weight * (pose.stretch - 1);
  const moving = {
    x, y, rotation: rotation + weight * pose.lean,
    scaleX: scaleX * scale / stretch, scaleY: scaleY * scale * stretch * (1 + weight * pulse * pose.pulse),
  };
  if (mode !== "body-only" && role !== "body") {
    moving.x += gaze * pose.gazeX * unit;
    moving.y += gaze * pose.gazeY * unit;
    if (role === "eye") moving.scaleY *= Math.max(0.07, pose.eyes);
    if (role === "mouth") {
      moving.scaleX *= 1 - 0.52 * pose.jaw;
      moving.scaleY *= 1 + jawScale * pose.jaw;
      moving.y += 2 * pose.jaw * unit;
    }
  }
  // A shared body pivot carries the face and its gaze around a rigid head.
  if (bodyPivot && !part.parent) {
    const dx = part.pivot[0] - bodyPivot[0], dy = part.pivot[1] - bodyPivot[1];
    const angle = weight * pose.lean * Math.PI / 180;
    const u = (dx + moving.x) * scale / stretch, v = (dy + moving.y) * scale * stretch;
    moving.x = u * Math.cos(angle) - v * Math.sin(angle) - dx;
    moving.y = u * Math.sin(angle) + v * Math.cos(angle) - dy;
  }
  moving.y += weight * pose.lift * unit;
  return moving;
}

/** Resolve parents first without nesting SVG groups or changing paint order. */
export function createLayout(parts: AvatarPart[], canvas: number, bodyPivot?: [number, number]) {
  const indices = new Map(parts.map((part, i) => [part.id, i]));
  const parents = parts.map(({ parent }) => {
    if (!parent) return;
    const index = indices.get(parent.part)!;
    return { index, anchor: parts[index]!.anchors![parent.anchor]!, follow: parent.follow };
  });
  return (pose?: Sample, mode: MotionMode = "full") => {
    const matrices: Matrix[] = [];
    function resolve(i: number): Matrix {
      if (matrices[i]) return matrices[i];
      const part = parts[i]!, parent = parents[i];
      const [px, py] = part.pivot;
      const [ax, ay] = parent?.anchor ?? part.pivot;
      const base = parent ? resolve(parent.index) : identity;
      const basis = inherit(base, parent?.follow);
      const { x, y, rotation, scaleX, scaleY } = local(part, canvas / 100, mode, pose, bodyPivot);
      const lag = mode === "face-only" ? 0 : pose?.secondary?.get(part.id) ?? 0;
      const radians = (rotation + lag) * Math.PI / 180;
      const cos = Math.cos(radians), sin = Math.sin(radians);
      const a = (basis.a * cos + basis.c * sin) * scaleX;
      const b = (basis.b * cos + basis.d * sin) * scaleX;
      const c = (basis.c * cos - basis.a * sin) * scaleY;
      const d = (basis.d * cos - basis.b * sin) * scaleY;
      const e = base.a * (ax + x) + base.c * (ay + y) + base.e - a * px - c * py;
      const f = base.b * (ax + x) + base.d * (ay + y) + base.f - b * px - d * py;
      return matrices[i] = { a, b, c, d, e, f };
    }
    return parts.map((part, i) => {
      if (!part.initial && !part.parent && (!pose || part.fixed || (!part.motion && !part.spring))) return;
      const { a, b, c, d, e, f } = resolve(i);
      return `matrix(${a} ${b} ${c} ${d} ${e} ${f})`;
    });
  };
}
