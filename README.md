# Floating GoXLR Panel

A lightweight native Windows mixer for GoXLR, Windows audio and monitor brightness. Built in Rust with a native floating UI: no WebView2, Chromium, Python or browser runtime.

<p>
  <img src="docs/mixer.png" alt="Native mixer with audio and brightness tiles" width="277">
  <img src="docs/settings.png" alt="Native settings with edge-arrow opacity selected" width="263">
</p>

*Screenshots are native renders using synthetic device data.*

## Features

- Control GoXLR Utility channels and Windows playback/recording endpoints.
- Add brightness circles for supported monitors and link them into groups.
- Arrange tiles freely, choose their sources and icons, and use separate mixers across monitors.
- Independently set the panel and edge-arrow idle opacity from 0 to 100%. Hover restores full visibility, and optional auto fold keeps the panel out of the way.
- Drag the edge arrow or empty panel background to move and dock, set custom scroll steps, and optionally keep the panel on top.
- Use the notification-area icon and opt-in Start at login. Your preferences are saved locally; the app reads current device levels at launch instead of applying saved volume or brightness values.

## Getting started

1. Download the Windows x64 release from the Releases page, extract it to a permanent folder, and open **Floating GOXLR Panel.exe**.
2. Keep [GoXLR Utility](https://github.com/GoXLR-on-Linux/goxlr-utility) running if you want to control GoXLR channels (default local API at 127.0.0.1:14564, one unambiguous connected mixer). It is not bundled or installed by this app. Ordinary Windows audio endpoints use Windows Core Audio.
3. Enable DDC/CI in supported external monitor settings if required. Brightness also depends on a compatible monitor, connection and driver; supported internal panels can use the native brightness interface. Unsupported, ambiguous or disconnected devices are shown as unavailable. This app does not simulate hardware brightness with a gamma adjustment or screen overlay.

The app was tested on Windows 11. Other Windows and hardware configurations may behave differently. The packaged release statically links the Microsoft C runtime; source builds with different compiler settings may require the Microsoft Visual C++ Redistributable (x64).

## Controls

| Control | Action |
| --- | --- |
| Audio circle: scroll | Adjust the selected audio source |
| Audio circle: right button + scroll | Adjust using the custom Audio step |
| Audio circle: deliberate center click | Mute/unmute; ring clicks and drags do not adjust audio |
| Brightness circle: scroll | Adjust the selected monitor |
| Brightness circle: left button + scroll | Adjust linked monitors together |
| Brightness circle: right button + scroll | Apply the custom Brightness step to the selected monitor |
| Brightness circle: both buttons + scroll | Apply the custom step to linked monitors |
| Opacity ring: scroll | Adjust the selected panel or arrow opacity |
| Edge arrow or blank mixer background: drag | Move and dock the mixer |
| Edge arrow: click | Fold/unfold the panel |

Open Settings to choose the **window/body** or **edge-arrow** icon below the opacity ring, enable or disable auto fold, customize the layout (pencil), set scroll steps (sliders icon), manage monitors, or enable Start at login. Auto fold is per mixer, and Start at login is global; both are **off by default**. At 0% idle opacity, entering the existing region with the cursor reveals it again. Editing, settings and active input prevent auto fold.

With keyboard focus in the panel, Tab and Shift+Tab select controls, Enter or Space activate a control, and the arrow keys adjust dials. Brightness and opacity also support Home/End for their minimum and maximum. Esc goes back or folds the mixer. Right-click the notification-area icon to open the primary mixer or exit.

## Optional volume feedback sound

No sound recording is included in the public release, and volume feedback is off by default.

If you want feedback, use a short sound **you own or have permission to use**. Place it at:

```text
%LOCALAPPDATA%\FloatingGoXLRPanel\volume-feedback.wav
```

Use a WAV with **48 kHz, 16-bit PCM stereo**, at most **250 ms** long. Enable feedback with the speaker/check icon in Settings. A newly added or replaced valid file is used on the next deliberate audio adjustment; a missing or invalid file produces no sound. This optional file stays on your own computer.

## Configuration and testing

Preferences are saved under `%LOCALAPPDATA%\FloatingGoXLRPanel`. Enabling Start at login creates only this application's own current-user startup entry and local launcher; Windows Startup Apps settings still apply. Exit through the notification-area menu before removing the executable.

This native build has been checked with renderer tests, simulated device and control tests, and read-only hardware discovery. Physical audio and monitor brightness changes were not performed during the release checks. Monitor support varies; not every hardware combination can be tested. The executable is small and does not bundle a browser runtime. Memory use depends on Windows, connected devices, the number of panels and their layouts; any individual measurement is a sample rather than a guaranteed RAM requirement.

### Build from source

Use Rust's Windows x64 MSVC toolchain, the Windows SDK (including the resource compiler), and Cargo:

```powershell
cargo build --release --locked
```

## Third-party notices

Floating GoXLR Panel is an independent project, not endorsed by GoXLR or TC-Helicon. Product names belong to their respective owners.

The interface uses **Lucide** v1.17.0 icons under the ISC license, including Feather-derived icons with MIT notices, preserved in [assets/lucide.LICENSE](assets/lucide.LICENSE). The dependencies' notices are provided separately in [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md) and the accompanying [licenses/](licenses/) directory.

No project-wide license grant is made by this README. Third-party licenses and notices remain applicable to their respective components.
