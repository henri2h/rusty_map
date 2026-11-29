---
name: screenshot
description: Run the rusty_map desktop app at phone size on a private headless display, click/type in it and take screenshots — to check a UI change. Also how to look at the connected phone (read-only).
---

# Checking the UI

## Desktop app at phone size (default)

`.claude/skills/screenshot/app.sh` does everything; `DIR` is your own scratchpad folder.

```bash
A=.claude/skills/screenshot/app.sh; D=<scratchpad>/app
$A start $D                      # builds with --features touch-preview, 412x860 window
$A shot  $D $D/home.png          # then Read the PNG
$A shot  $D $D/bottom.png 420x140+0+720   # crop to save tokens: look at the part you changed
$A click $D 200 36               # e.g. the search box
$A type  $D "Gare de Lyon"; $A key $D Return
$A stop  $D                      # always stop when done
```

- Crop screenshots to the region you changed: a full 412x860 frame costs far more tokens than
  a strip.
- Desktop has no location: the locate button and the location dot don't show. Navigation can be
  simulated with `RUSTY_MAP_SIMULATE_WALK=1` (see `src/location.rs`).
- No multitouch under Xvfb (twist/pinch can't be checked); the wheel zooms (`xdotool click 5` =
  out).
- Insets (status/navigation bar) are 0 on desktop: phone-only spacing needs the phone.

## The phone (read-only, only when the user asks)

Never install, launch, tap or type on the phone. Reading is fine when asked:

```bash
adb devices
adb -s <serial> exec-out screencap -p > <scratchpad>/phone.png
```

The phone is 1080x2424 @ 420 dpi (≈ 411 dp wide): halve-ish coordinates mentally (÷2.625).
Check the APK's build time against your edits before blaming the code
(`ls -la AndroidApp/app/build/outputs/apk/debug/`).
