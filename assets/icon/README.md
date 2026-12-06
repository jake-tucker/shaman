# The App icon

Shaman's mark on a fill, as each operating system takes it. Two files here are sources, and everything else is
derived from them by one command, run on a Mac with Xcode 26 or newer:

```sh
scripts/app-icon.sh
```

| File | What it is |
|---|---|
| `AppIcon.icon/` | Source: the Apple form, an Icon Composer file (`icon.json`, the fill and the layer, and `Assets/mark.svg`), compiled directly by `ios/Shaman.xcodeproj` for iOS and by the script for macOS |
| `app-icon.svg` | Source: the whole picture for Windows and Linux, the mark on a flat teal rounded square |
| `Assets.car`, `AppIcon.icns` | Derived: the `.icon` compiled, and its fallback, for a bundle's `Contents/Resources` |
| `app-icon.ico` | Derived: 16 to 256 px, linked into the Windows executable |
| `app-icon-48.png`, `app-icon-256.png` | Derived: Linux's icon theme sizes; the 256 is also the Windows toast's and the image the running app holds |

Edit only the sources, then run the script and commit what it wrote. The derived files are never edited by hand,
and nothing in CI checks them against the sources. The script's header says what each derived file is for and
where it goes; `crates/shaman-desktop/AGENTS.md` says how the app takes them.
