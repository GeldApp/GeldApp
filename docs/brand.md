# GeldApp visual identity

GeldApp uses a navy, ink and brass identity on neutral surfaces. The open-ledger mark is shared across the app, browser favicon, wordmark and Tauri source icon.

## Palette

| Role | Color | Use |
| --- | --- | --- |
| Navy | `#203650` | Primary actions and balance |
| Deep navy | `#172536` | Text and dark surfaces |
| Brass | `#AD7E28` | Ledger entry, selected navigation and chart accents |
| Muted | `#526170` | Supporting text |
| Neutral gray | `#F5F6F7` | Main canvas |
| Pale gray | `#EDF0F2` | Navigation rail |

Brass is a compact accent. Chart series use navy and brass; transaction totals distinguish incoming money.

## Assets

- `public/geldapp.svg` and `public/geldapp-mark.svg` share the editable site mark for browser tabs and the compact app rail.
- `public/geldapp-wordmark.svg` is the editable lockup.
- `src-tauri/icons/app-icon.svg` is the editable desktop icon source. `npm run tauri -- icon src-tauri/icons/app-icon.svg` regenerates the standard Tauri PNG, ICNS, ICO, Android, and iOS assets.
- `brand-sheet.svg` presents the mark and palette.

Bundled variable Manrope headings and DM Sans interface text keep the typography consistent with the site. The SVG path remains editable and scales cleanly at small sizes.

## Interface treatment

Neutral surfaces, clear section headings and fine dividers keep transactions and settings readable. Navy anchors primary actions and the balance, while brass marks selected navigation and the identity.
