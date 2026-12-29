# PLO5 Equity Lab — native app (Rust + Slint)

The PLO5 engine (`../engine`) with an interface written in
[Slint](https://slint.dev), all in Rust: one program file, no browser
engine, no installer. This is the app that gets new features; `../desktop`
is an older version of it.

It is made to sit next to Poker Solver: the same colours, typeface, table
and sheets of cards, and a button at the top that opens it.

## Using it

Three screens and the settings, on Ctrl+1 to 4. Everything can be reached
with Tab and the arrow keys, and is labelled for screen readers.

### Calculator

Click a card on the sheet, or type it (`A` then `h` = A♥), to deal it to the
marked place; Ctrl+V pastes a hand; right-click or Backspace takes a card
back. Enter calculates, Esc stops; with **Auto** on it calculates by itself.
Click a player at the table to choose who holds what: a hand, a range or any
hand. **+** adds a player, up to six.

With a flop or a turn out, the sheet then shows a player's equity after each
card that can come: **Equity**, or **Change** from now. **Every river** shows
it for both cards to come, by rank. Below it, the cards are grouped by what
they do.

The tabs show the hands everyone ends up with, how equity is spread over
each player's hands (**Equity graph**), the dead cards, and hands at a given
strength or equity (**Find a hand**).

### Ranges

The grid holds all hands of a street in a hundred squares, by strength, 100
the best. Paint squares in or out with the mouse, or use the buttons:

- **Before the flop**: only hands from the top so many percent, and only
  some types of them. A villain who plays the top 40% does not have the
  rest, whatever the flop.
- **On this flop** (turn, river): what they make there, and which part goes
  on. Each street keeps its own part when the next card comes.

The bars count the hands of each type, and six hands are dealt from the
range as examples. The box below the grid shows the range as text, and takes
one: `[60-100;AA:ds]70-100{set, nfd:wrap}` is the top 40% before the flop
that are double-suited aces, of those the best 30% on this board, of those
a set or a wrap with the nut flush draw. `,` means or, `:` means and, `!`
means not, and parentheses group. **Hand types** lists them all. **Save
range** keeps a range under a name.

### Trainer

**Guess equity** asks how much of the pot is yours: choose the street, how
many opponents, what they hold, and one board or two. **Stack off?** asks
whether to get the money in on a flop. After the answer, the sheet shows
where your equity goes on the next card, and **Open in calculator** takes
the hand along.

### Poker Solver

**Open Poker Solver** starts it. The app looks in its own folder and those
around it, in a folder called `Poker Solver` or `poker-solver` on drives C, D
and E, and in the usual places for programs. If it is somewhere else, it asks once; **Settings → Poker Solver** changes it.

## Animations

- **Cards fly** between the sheet and their places along a shallow arc.
  Places and the sheet report where they are, and `src/anim.rs` drives the
  flight frame by frame on an overlay layer.
- **Numbers count** to new values, and bars grow and shrink to theirs.
- Screens, toasts and dialogs **fade in**; trainer hands are dealt one card
  after the other; the Calculate button shows progress while it runs.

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
GPU: it looks the same, but animations are less smooth. If the GPU fails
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
src/main.rs         app state <-> UI sync, engine calls, keyboard
src/calc.rs         calculator state (dealing order, validation, request specs)
src/range.rs        a range: its part of each street, as text and in words
src/rangeview.rs    the ranges screen: painting, counts, saved ranges
src/analysis.rs     the sheet of next cards, every river, equity graph
src/trainer.rs      the two trainers
src/engine_host.rs  the engine on its own thread: queue, progress, cancel
src/anim.rs         card flights between the sheet and the table
src/persist.rs      settings, last setup, trainer stats; file locations
src/platform.rs     error dialogs, crash report, choice of renderer
src/ui_tests.rs     every control on every screen: name, role, no mouse needed
windows/            icon and application manifest embedded in the .exe (build.rs)
ui/data.slint       data model, theme, motion settings
ui/app.slint        the window: top bar and screens
ui/calculator.slint, ranges.slint, trainer.slint, settings.slint   the screens
ui/felt.slint       the table and its seats
ui/sheets.slint     the sheets: cards, rivers, range grid, table of hands
ui/cards.slint      cards and places    ui/widgets.slint  controls
ui/dialogs.slint    saved ranges, list of hand types
ui/fonts/           Outfit (SIL Open Font License, see Outfit-OFL.txt)
```

`cargo test -p plo5-native` runs the tests (without `--release`: the
interface tests need a debug build).

## Licensing note

Slint is available under GPLv3, a royalty-free licence for desktop apps,
or a commercial licence. This app uses the royalty-free licence, whose
condition is attribution: the "Made with Slint" badge in Settings → About.
Keep it there if you distribute the app. The PLO5 code itself stays MIT.
