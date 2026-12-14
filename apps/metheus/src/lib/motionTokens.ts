// Durations are in seconds for motion/react. Keep the CSS mirror in index.css in sync.
export const motionTokens = {
  duration: { fast: 0.1, normal: 0.2, slow: 0.4 },
  ease: {
    enter: [0.23, 1, 0.32, 1],
    exit: [0.7, 0, 0.84, 0],
  },
  spring: { type: "spring", stiffness: 400, damping: 36, mass: 1 },
} as const;
