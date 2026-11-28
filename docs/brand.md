# GeldApp visual identity

GeldApp’s engraved G takes its character from banknote lettering and printers’ monograms, not from a stock font glyph. A broad, sculpted left bowl carries the weight; a fine crown and baseline keep it light. The tall upper terminal and inward-cut crossbar give the open letter its asymmetry. One diagonal cut supplies the detail—no coins, arrows, ornament, gradients or shadows.

## Palette

| Role | Color | Use |
| --- | --- | --- |
| Forest | `#153F35` | Primary actions, balance card, app mark |
| Deep forest | `#10372F` | Toasts and high contrast surfaces |
| Ivory | `#F6F7F3` | Main app canvas and mark foreground |
| Ink | `#1C2D28` | Main text |
| Muted | `#53675F` | Supporting text |
| Citrus | `#C3CD87` | Selected chart values and interface accents; not used in the logo |
| Sage | `#E3EEE7` | Secondary category surface |

## Assets

- `src-tauri/icons/app-icon.svg` is the canonical icon source: one bespoke ivory path on a rounded forest tile, with a transparent outer margin.
- `public/geldapp.svg` is the identical square mark used as the browser favicon.
- `public/geldapp-mark.svg` is the identical mark used in the sidebar and loading state.
- `public/geldapp-wordmark.svg` is the editable larger lockup. Its mark uses the same path and tile geometry.
- Generated PNG, ICNS, ICO, Windows/store, Android and iOS assets live in `src-tauri/icons/`.
- `brand-sheet.svg` presents the same artwork and distinguishes the two-color logo from the wider interface palette.

The mark is self-contained SVG artwork with no font dependency. The editable wordmark label and brand-sheet text use Manrope and DM Sans, the app’s bundled heading and interface fonts. Keep the G’s open counter, thick/thin contrast and rounded tile intact; do not restore the previous citrus square. The drawing is intended for 16/32px icons and the 37/40px sidebar; actual small-size and platform rendering still require visual review.

## Regenerating native icons

From the repository root, using the project’s installed Tauri CLI:

```sh
npm run tauri -- icon src-tauri/icons/app-icon.svg --output src-tauri/icons --ios-color '#153f35'
```

Run the command without `--png`: that option replaces the default family instead of adding sizes. The command regenerates the general PNGs, ICNS, ICO, Windows/store sizes, Android launchers and iOS sizes. Forest is explicitly used for the opaque iOS background; desktop assets retain their transparent outer margin and rounded tile.

When changing the source path, copy the same geometry into both public square SVGs and the scaled mark in the wordmark and brand sheet before regenerating. Generated assets are committed, but icon generation alone does not establish native bundle or physical-device appearance.

## Interface treatment

The warm ivory canvas, fine green-gray dividers, compact all-caps labels, and dark forest primary action keep dense financial information legible. Neutralized category tints make amounts and navigation carry more of the hierarchy. The compact rail uses the mark alone.

This sheet documents the interface brand as implemented. It makes no claim about native platform UI outside the generated icon assets.
