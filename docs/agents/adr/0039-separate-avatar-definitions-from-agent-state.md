# Separate avatar definitions from agent state

## Status

Accepted for the avatar package design. The desktop integration is pending.

## Decision

Metheus interprets conversation events and supplies a shared set of visual states to an independent avatar package. Each Avatar Style defines how its parts and expressions convey those states. A cat can tilt its head while a plant bends at the rim of its pot. Both need to distinguish waiting for a result from waiting for the user.

Use a versioned, declarative JSON schema for avatar definitions. Authors can combine SVG artwork, part variants, palettes, attachment points, expressions, motions and transitions without writing JavaScript. The first release uses styles maintained in this repository. Keep the Metheus avatar and brand logo in separately maintained resources. The application controls the logo independently of any Bot.

The package resolves an avatar’s appearance separately from its motion. Explicit choices take priority over seeded choices, followed by style defaults. Each part has its own random sequence so that adding a tail option cannot change the eyes. The same style revision, seed and overrides reproduce the same appearance.

The Agent Daemon owns the saved avatar configuration as part of the Bot profile. A choice made on one device must be available on another device connected to the same daemon. The configuration records the user’s visual choices, including Avatar Personality. This only affects how the character moves. Authors can refine existing artwork and add new variants independently. The desktop renders it at the size appropriate to each surface and derives its current motion from live activity. Animation progress and rendered SVGs stay out of the Bot profile.

The motion engine combines reusable actions with style-specific timing, pivots and constraints. When the state changes mid-motion, the avatar continues from its current pose and velocity. This keeps a change of activity from resetting the character or detaching a moving part.

## Considered Options

[DiceBear’s definition schema](https://www.dicebear.com/create-styles/definition-schema/) provides a useful model for components, color groups and animation timelines. Adopting it directly would leave authors needing a second convention for how a change in work interrupts a motion, what pose follows a one-time action and which parts stay attached during a transition. Owning the definition format keeps those decisions together and makes the project responsible for validating and versioning it.

Desktop-only preferences would lose the user’s chosen colors and parts on a second device. A saved picture would preserve those colors but could not reproduce the character’s articulated motion. The desktop uses the saved choices with the current artwork. There is no previous avatar format to migrate.

See the [design notes and prototype](../../research/bot-avatar-motion.md) for the selected styles and examples.
