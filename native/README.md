# PLO5 Equity Lab — native app (Rust + Slint)

The PLO5 engine (`../engine`) with an interface written in
[Slint](https://slint.dev), all in Rust: one program file, no browser
engine, no installer. This is the app that gets new features; `../desktop`
is an older version of it.

## Using it

Click the deck or type cards (`A` then `h` = A♥), paste a hand with Ctrl+V,
right-click or Backspace to remove a card, Enter to calculate, Esc to
cancel, Ctrl+1…4 to switch views. Everything can also be reached with Tab
and the arrow keys, and is labelled for screen readers.

### Ranges

Set a player to **Range** and pick a band of hands by strength: with cards
on the board, by strength on that board. Under **Filters** the range is
narrowed further:

- **Preflop**: only hands from this band before the flop. A villain who
  plays the top 40% does not have the rest, whatever the flop.
- **Hands**: types of starting hand, such as `AA:ds, rundown`.
- **Flop**, **Turn**: the part of the range that went on at each street
  (single board, once the next card is out).
- **Now**: types of hand on this board, such as `set, nfd:wrap`.

`,` means or, `:` means and, `!` means not, and parentheses group. **Hand
types…** lists them all. The number of hands left is shown next to the
player. The folder button saves a range under a name, or loads one.

### Analysis

- **Hand types**: what each player ends up with, and how often.
- **Next card**: your equity after each card that can come, on a flop or a
  turn. Blue cards help, red ones hurt.
- **Equity graph**: each player's hands from best to worst by their equity
  against the others, so you can see whether a range is all middling hands
  or a mix of strong and weak ones.

### Trainers

**Trainer** asks for your equity against random hands. **Stack-off** asks
whether to get the money in on a flop; *Hands played preflop* sets which
hands everyone would have seen that flop with.

## Animations

Rebuilt natively rather than borrowed from a web library:

- **Cards fly** between the deck and their slots (dealing, removing,
  random boards, pasted and found hands) along a shallow arc with a little
  overshoot, growing or shrinking to the slot size. Slots and the deck
  report their window positions, and `src/anim.rs` drives the flight frame
  by frame on an overlay layer.
- **The selection ring glides** from slot to slot as you deal.
- **Sliding pills** in every segmented control and the sidebar, springy
  switches, chevrons that rotate.
- **Numbers count** to new values; equity bars, hand-type bars and the
  pot-share donut spring to their new sizes.
- Players, panels, toasts and dialogs **fade and grow in**;
  removed players fade out and collapse; the Calculate button rolls over
  to Cancel with a live progress bar.
- Trainer hands **deal in with a flip**, the answer bar fills and the
  grade pops.

Settings → Animations → Reduced turns the motion off (fades stay).

## Run it

You need [Rust](https://rustup.rs). From the repository root:

```bash
cargo run --release -p plo5-native
```

On Linux you also need the usual desktop libraries (most desktops have
them): `libxkbcommon-x11`, `libfontconfig`, and OpenGL.

### On Windows

Run `build-native.bat` from the repository root. It builds the app and
puts it in `dist\PLO5 Equity Lab.exe`: a single self-contained file
(fonts and the engine are built in) that you can copy anywhere and
double-click. You need [Rust](https://rustup.rs) with its default MSVC
toolchain and the Visual Studio Build Tools ("Desktop development with
C++"), which the Rust installer offers to set up.

It is a regular Windows program:

- no console window; the app's icon in Explorer, the taskbar and Alt-Tab;
  version details in the file's Properties;
- an application manifest: sharp text and graphics at any display scaling,
  including when the window moves between monitors with different
  scaling; current-style file dialogs; UTF-8 file names; long paths;
- errors at start-up and crashes are reported in a message box rather
  than the window just not appearing.

### Graphics

The window is drawn with the GPU (OpenGL 2 or later). Where there is none,
as over Remote Desktop or in many virtual machines, it is drawn without the
GPU, with plainer colours, no shadows and less smooth animation. If the GPU fails
while the window opens, the app reopens without it and tries the GPU again
at the next start; after two failures in a row it waits a week or for an
update.
**Settings → Graphics** shows what is in use and can force either one. If
the window opens but stays blank, start the app once with the environment
variable `SLINT_BACKEND=winit-software` and choose *Software* there.

### The preflop rank table

Preflop percentiles and preflop ranges need `plo5rank.bin` (the same file
the C tools and the other apps use). A development build uses the one in
the repository root if `plo5setup` already made it. Otherwise open
**Settings → Build now** (about a minute on four cores, with progress and
cancel), or **Use an existing file…** to import one. Release builds keep
their copy, plus settings, saved ranges and your last setup, in the per-user data folder
(`%APPDATA%\PLO5 Equity Lab` on Windows, `~/.local/share/PLO5 Equity Lab`
on Linux, `~/Library/Application Support/PLO5 Equity Lab` on macOS).

### Flop rankings

On a flop, hands are ranked over all 1,176 turns and rivers, which takes
about a second per flop. **Settings → Flop rankings → Quick** samples 100 of
them, as the older programs do: faster, but a hand can land several
percentiles from where it belongs.

## Layout

```
src/main.rs         app state <-> UI sync, engine calls, keyboard, trainers
src/calc.rs         calculator state (dealing order, ranges, validation, request specs)
src/analysis.rs     the analysis window: next-card map, equity graph
src/engine_host.rs  the engine on its own thread: queue, progress, cancel
src/anim.rs         card flights between the deck and the slots
src/persist.rs      settings, last setup, trainer stats; file locations
src/platform.rs     error dialogs, crash report, choice of renderer
src/ui_tests.rs     every control on every screen: name, role, no mouse needed
windows/            icon and application manifest embedded in the .exe (build.rs)
ui/data.slint       data model, theme, motion settings
ui/cards.slint      cards, slots, deck      ui/widgets.slint  controls
ui/calculator.slint, trainer.slint, settings.slint, app.slint   the views
ui/dialogs.slint    analysis, saved ranges, list of hand types
ui/fonts/           Inter (SIL Open Font License, see Inter-LICENSE.txt)
```

`cargo test -p plo5-native` runs the tests (without `--release`: the
interface tests need a debug build).

## Licensing note

Slint is available under GPLv3, a royalty-free licence for desktop apps,
or a commercial licence. This app uses the royalty-free licence, whose
condition is attribution: the "Made with Slint" badge in Settings → About.
Keep it there if you distribute the app. The PLO5 code itself stays MIT.
