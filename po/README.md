# Translating Legion Control

`legion-control.pot` has every text of the app, with a comment that says where it shows. Each language is
one PO file, `<language>.po`, for Poedit, Gtranslator, Lokalize, Weblate or a text editor. You need no
gettext tools and no code; the commands below need only Rust.

## A new language

```sh
cargo run -p legion-control-l10n -- ro        # makes po/ro.po (pt_BR for a region)
```

If it says that the language is not in `languages.rs`, add a line there: its own name, its plural rule
and how it writes numbers. When most texts are translated, add the language to `LINGUAS`: only those are in
the app. A text without a translation shows in English.

## See it

```sh
LEGION_CONTROL_LANG=ro cargo run -p legion-control -- --demo
LEGION_CONTROL_LANG=ro cargo run -p legion-control -- --demo --screenshot settings --width 400
cargo test -p legion-control-l10n             # finds mistakes in the PO files
```

## Rules

- **`{names}` in braces** are filled in by the app. Keep each of them, as it is; its place is yours.
- **Plurals**: your tool shows one field for each form. `{n}` is the number. A form that is only for 1 may do
  without it ("a game"), but not one that is also for 0 (French) or 21 (Russian).
- **Numbers**: the app writes them in the style of your language. Use that style in your texts too ("60 %").
- **Spaces** at the ends of a text stay, and so does " · " between two pieces of information.
- **Length**: “At most about … letters” in a comment means that the rest is cut off there. Other texts wrap;
  “take two lines” and “keep the choices in one row” are only advice.
- **Tone**: short and plain, in the words of your language's GNOME. Address people as GNOME does there.
- **The same word for the same thing**: the thermal modes (Quiet, Balanced, Performance, Custom), the charging
  modes (Normal, Conservation, Rapid) and the pages of the app appear in many sentences. Choose your words for them
  first. `{mode}` is filled in with such a name as it is; if it does not fit your sentence, write the sentence around
  it ("the mode “{mode}”").
- **Different words for one thing** in the English texts:
  - dedicated GPU, discrete GPU, NVIDIA GPU, dGPU: the GPU that can be switched off. The integrated GPU (iGPU) is
    part of the processor.
  - built-in screen, internal display, panel: the laptop's own screen.
  - full-power adapter: the charger that came with the laptop. A weaker charger is any other one.
  - system service: the part of the app that runs in the background with administrator rights. A kernel module
    and a kernel driver are the part that is a driver.
- **Quotation marks** are those of your language („…“, «…», “…”).
- **These stay in English**: Legion Control, Lenovo, Legion, NVIDIA, GNOME, Steam, Proton, Lutris, Heroic, GitHub;
  CPU, GPU, iGPU, dGPU, EC, BIOS, MUX, RGB, USB, LVFS, fwupd; the GPU modes Hybrid and Hybrid-Auto (“iGPU only” and
  “dGPU only” are translated except for iGPU and dGPU); cTGP and Dynamic Boost; names of files, programs and
  commands; and menus of BIOS setup, which is in English.
- **Keys** (Ctrl, Super, NumLock, Fn) have the names that keyboards in your country have printed on them.

## When a text of the app changes

`cargo run -p legion-control-l10n` brings the template and all PO files up to date. A translation whose English
text has changed is marked *fuzzy* ("needs work") and not used until somebody looks at it: correct it and
remove the mark. Texts that are gone stay at the end of the file, in case they come back. The command also
writes the translations of the desktop entry, the password dialog and the software centre's description
(AppStream metainfo) into `data/`: do not edit those there.
