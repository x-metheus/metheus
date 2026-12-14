import type { AvatarEmotion, AvatarFrame } from "./frame";
import { onFrame } from "./scheduler";

/** Milliseconds from the start of a recording. */
export interface AvatarEvent {
  at: number;
  frame: AvatarFrame;
}

/** A finite playback timeline. Live avatars need only supply `frame`. */
export class AvatarClock {
  private position = 0;
  private running = false;
  private rate = 1;
  private range: readonly [number, number] | undefined;
  private override: AvatarEmotion | undefined;
  private viewers = 0;
  private stop: (() => void) | undefined;
  private recording: readonly AvatarEvent[];
  private readonly listeners = new Set<() => void>();

  constructor(events: readonly AvatarEvent[], readonly duration: number) {
    if (!Number.isFinite(duration) || duration <= 0 || events[0]?.at !== 0 ||
        events.some(({ at }, i) => !Number.isFinite(at) || at > duration || (i > 0 && at <= events[i - 1]!.at))) {
      throw new RangeError("Provide ordered events from zero through the recording duration");
    }
    this.recording = events;
  }

  get events() { return this.recording; }
  get time() { return this.position; }
  get playing() { return this.running; }
  /** Preview one emotion across the recording without editing the original frames. */
  get emotion() { return this.override; }
  set emotion(value: AvatarEmotion | undefined) {
    if (this.override === value) return;
    this.override = value;
    this.notify();
  }
  present(frame: AvatarFrame): AvatarFrame {
    return this.override ? { ...frame, emotion: this.override } : frame;
  }
  /** Loop playback over [start, end) in milliseconds. Paused seeks and steps remain unrestricted. */
  get loop() { return this.range; }
  set loop(value: readonly [number, number] | undefined) {
    if (value && !(0 <= value[0] && value[0] < value[1] && value[1] <= this.duration)) {
      throw new RangeError("Expected a non-empty range inside the recording");
    }
    this.range = value;
    if (this.running) this.play();
    else this.notify();
  }
  get speed() { return this.rate; }
  set speed(value: number) {
    if (!Number.isFinite(value) || value <= 0) throw new RangeError("Expected a positive playback speed");
    this.rate = value;
    this.notify();
  }
  get frame() {
    let i = this.events.length - 1;
    while (i > 0 && this.events[i]!.at > this.time) i--;
    return this.events[i]!.frame;
  }

  play() {
    const [start, end] = this.range ?? [0, this.duration];
    if (this.position < start || this.position >= end) this.position = start;
    this.running = true;
    this.sync();
    this.notify();
  }

  pause() {
    this.running = false;
    this.sync();
    this.notify();
  }

  step(direction: -1 | 1) {
    this.running = false;
    this.seek(this.time + direction * 1000 / 60);
  }

  seek(ms: number) {
    if (!Number.isFinite(ms)) throw new RangeError("Expected a finite time");
    this.position = Math.max(0, Math.min(ms, this.duration));
    if (this.position === this.duration) this.running = false;
    this.sync();
    this.notify();
  }

  /** Editing from an earlier instant discards the superseded future. */
  interrupt(frame: AvatarFrame) {
    this.recording = [...this.events.filter(event => event.at < this.time), { at: this.time, frame }];
    this.notify();
  }

  subscribe(listener: () => void) {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  }

  /** Only visible, moving consumers keep the clock advancing. */
  observe() {
    this.viewers++;
    this.sync();
    return () => {
      this.viewers--;
      this.sync();
    };
  }

  private sync() {
    if (!this.running || !this.viewers) {
      this.stop?.();
      this.stop = undefined;
    } else if (!this.stop) {
      let last = performance.now();
      this.stop = onFrame(time => {
        if (time <= last) return;
        const delta = (time - last) * this.rate;
        last = time;
        const next = this.time + delta;
        if (this.range && next >= this.range[1]) {
          const [start, end] = this.range;
          this.seek(start + (next - end) % (end - start));
        } else {
          this.seek(next);
        }
      });
    }
  }

  private notify() {
    for (const listener of this.listeners) listener();
  }
}
