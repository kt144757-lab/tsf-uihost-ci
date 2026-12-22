# tsf-uihost-ci

CI-only mirror of the **TsfUiHost** external WebView host (TAURI 2 + system WebView) used by the TsfClient Minecraft mod.

Why this repo exists: the macOS binaries can only be produced on macOS hardware. This repository builds them on a GitHub macOS runner and publishes the artifacts as release assets.

- Workflow: `.github/workflows/build-macos-host.yml`
- Targets: `aarch64-apple-darwin` (Apple Silicon) and `x86_64-apple-darwin` (Intel)
- Outputs: release `uihost-1.1.0`, assets `tsf-ui-host-macos-arm64` and `tsf-ui-host-macos-amd64`

The host itself is a thin window shell: it opens a local page served by the mod's loopback HTTP server, so the same binary works on every OS.
