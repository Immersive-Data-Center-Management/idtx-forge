# Summary

[Start here](introduction.md)

# Build an experience

- [1. Understand the system](system.md)
- [2. Prepare the environment](setup.md)
- [3. Follow the example](tutorial/01-example-tour.md)
  - [Project setup and manifest](composition/project.md)
  - [USD authoring conventions](composition/usd.md)
  - [Author the example world](tutorial/02-usd-world.md)
  - [Implement its behaviors](tutorial/03-behaviors.md)
  - [Play and verify the example](tutorial/04-interactions.md)
  - [Optional: spawn a prepared asset](tutorial/05-spawning.md)
  - [Optional: authored clips and event routing](tutorial/06-animation-and-routing.md)
  - [Optional: reuse a shared Rust module](tutorial/07-shared-modules.md)
- [4. Compose players and levels](composition/player-and-levels.md)
  - [Add multiplayer to an experience](composition/multiplayer.md)
- [5. Test at each boundary](testing.md)
- [6. Cook and inspect the payload](delivery/cooking.md)
- [7. Package for target devices](delivery/targets.md)
- [8. Diagnose, optimize and release](operations.md)
- [9. Extend the experience](extensions.md)

# Behavior SDK reference

- [Find an API](reference/sdk-overview.md)
- [Experience authoring contract for coding agents](reference/agent-guide.md)
- [Public API reference and code examples](reference/behavior-sdk.md)
- [Audio, buffers and isolated processing](reference/audio.md)
- [Host contracts, capabilities and limits](reference/behavior-host.md)
- [Widget authoring and pointer ownership](reference/widgets.md)

# Complete example project

- [Reproduce Signal Room](example/index.md)
  - [Project, input and agent files](example/project-files.md)
  - [USD asset and level files](example/usd-files.md)
  - [Behavior source files](example/behavior-files.md)
  - [Optional spawn extension files](example/spawn-files.md)

# Appendices

- [Package compatibility and component map](appendices/implementation-map.md)
- [Screenshot capture guide](appendices/screenshots.md)
- [Handbook validation record](appendices/validation.md)
