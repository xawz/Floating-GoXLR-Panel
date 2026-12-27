# Floating GoXLR Panel v0.1.3

First public native Rust build for Windows.

- Native mixer for GoXLR Utility channels and Windows audio, with linked brightness controls for supported monitors.
- Customizable tile placement, sources, icons, scroll steps and per-monitor mixers.
- Drag an empty panel area or the edge arrow to move/dock.
- Independent 0–100% panel and edge-arrow idle opacity, with full visibility on hover.
- Optional auto fold and Start at login, both off by default.
- Multi-resolution app and tray icon, native tooltips and true-zero transparency.

No WebView2, Chromium, Python or browser runtime. GoXLR channels require GoXLR Utility; brightness requires a supported native display interface. The public build contains no sound recording. You may optionally supply your own compatible volume-feedback WAV, as documented in the README.

See the README for installation, controls, device compatibility and testing limitations.
