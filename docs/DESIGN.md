# Design v1 — fm

Brief: "sleek, modern, mainly like macOS Finder, with a Windows touch". Finder gives the structure and calm; Windows gives the materials, glyphs, accent and conventions.

## Intent
- **Who:** one person on a desk PC, all day long: downloads, projects, photos, OneDrive. Opens it hundreds of times a day, mostly from the keyboard.
- **Task:** get to a file and act on it (open, rename, move, find). Content is the focus; chrome recedes.
- **Feel:** calm, precise, quiet. Finder's restraint on Windows 11 materials.

## Structure
```
┌──────────────── Mica (chrome) ─────────────────────────────────────── _ □ × ┐
│ [▤] [‹][›]  Dokumenty                 [▦ ☰ ▥ ▭] [⋯]   [⌕ Hledat        ]  │  52 px unified toolbar
│┌ sidebar (Mica) ┐╭─────────────── content card (opaque) ───────────────────╮│
││ ◷ Nedávné      ││ Název                  Změněno         Velikost  Druh   ││
││ ⌂ Domů         ││ ▸ 📁 Faktury           Dnes 9:41          —     Složka   ││
││░▤ Dokumenty░░░░││ ███ 📄 Smlouva.pdf ███ Včera 18:02    1,2 MB  PDF       ││  selection = accent capsule
││ ───────────    ││                                                          ││
││ ☁ OneDrive     ││                                                          ││
││ ▭ Místní (C:)  ││                                                          ││
││   ▬▬▬▬▬▬▬▬──   ││                                                          ││
││ ───────────    ││                                                          ││
││ ● ● ● ● ● ● ●  │├──────────────────────────────────────────────────────────┤│
││ ───────────    ││ C: › Uživatelé › Dokumenty            12 položek, 34 GB volných ││  28 px path + status
││ 🗑 Koš          ││                                                          ││
│└────────────────┘╰──────────────────────────────────────────────────────────╯│
```
- The classic look, drawn above: L-shaped chrome on Mica (toolbar + sidebar); content sits on an opaque card with an 8 px top-left radius and a hairline edge — the Windows 11 Explorer material, Finder's proportions.
- Caption buttons stay Windows (46×32, Segoe Fluent glyphs, snap layouts on maximize).
- Tabs appear between toolbar and card only with ≥2 tabs (Finder).
- The glass look (Nastavení › Vzhled) keeps this structure and changes the material, see [Glass](#glass-look).

- **Small windows:** the smallest is 420 × 320. Below 600 px the sidebar hides; as the toolbar gets tight the search field becomes an icon, the four view buttons one menu button, and at the smallest width that one goes too (views stay in ⋯). The title always keeps room; in glass it never lies on the sidebar's panel. The optional Up arrow (Nastavení › Vzhled) goes last, below 460 px (480 in glass). In sheets a control that does not fit beside its text goes under it, and a description breaks rather than being cut (those of the two looks take the second line from their pictures, so the page gets no higher).
- **Two panes** share the one card, divided by a hairline (7 px to grab, one pixel wider under the pointer and while held, as the edge of the sidebar), each with its own header, list and bottom bar. Nothing is dimmed: the pane in use has a 2 px accent line along its top edge, inset by the corner radius (quiet ink when the window is inactive); in the other the selection is `sel_inactive`, in high contrast an outline, and the last folder of its path is in `ink2`. A small ✕ at the end of each bottom bar closes that pane. The progress of file operations shows once, in the right pane's bar. A pane is at least 260 px wide; where two do not fit, the one in use has the card and the tab strip shows. In Columns the preview beside a column has at least 200 px there, or it is left out.
- **Slim bar:** a place with something to do as a whole (Koš, an open archive, a folder that refused access) has one 36 px bar over the list, in the slot of the search scope bar.
- **Groups** fold by the arrow after their count; the header stays.

## Signature
Colour moves from the chrome into the content ("Vlastní tvář", chosen 2026-11-20). The sidebar is neutral: Phosphor bold icons in `ink2`, no section headers, three groups (places · storage · tags) set apart by hairline dividers, Koš at the bottom. The selected place is a quiet accent tint (14 % light, 20 % dark, radius 6) with a semibold label and its icon switched to Phosphor fill in `accent_glyph`. Drives show how full they are as a 3 px bar (accent; #D13438 from 90 %). Tags are a row of 14 px dots (24 px targets, name on hover). Content rows select as a solid accent capsule with white text (grey when the window is inactive); small type glyphs turn white on it.

**File icons (fm draws them):** a type-coloured Phosphor bold glyph at ≤ 24 px; above that a page (96-unit template, 10 radius, folded corner) tinted with the type colour (fill 14 % light / 22 % dark, outline 34 %, fold 40 %) carrying the type glyph and, from 72 px, the extension. Folders are amber (light #DB9A26 back / #F4B740 front, dark #C08420 / #E3A93A); the user's known folders (home, Plocha, Dokumenty, Stažené, Obrázky, Hudba, Videa, OneDrive) carry their sidebar glyph pressed into the front. The shell keeps what only it knows: programs and shortcuts (exe, lnk, ico, url, msi…), folders whose desktop.ini gives them their own icon (a read-only or system folder whose shell icon is still the plain folder, like Program Files, is fm's), drives, items that exist only in the shell (network computers, phones), and real thumbnails (photos, videos, documents with a preview). The type comes from the full path when there is one, so Koš items listed without their extension still get their type from the $R… file. Selected tiles draw the page in the selection's text colour.

**Marks of a sync client:** 12 px at the right end of the name in lists; on an icon from 32 px a small plate (18 high, `card` with an `edge` hairline) at its lower right corner, the arrow of a link being on the left. `ink3`: cloud (only online), check (on this device), check in a filled circle (always kept), arrow round (waits), dash (left out), a person (shared, left of the state). `accent_glyph`: arrow round (synchronises). `danger`: cross in a filled circle (error), triangle (warning). Every state has a shape of its own but waiting and synchronising, which differ by colour only; the tooltip says it in words. On a selected row all take its text colour.

## Tokens (`crates/app/src/theme.rs` is the source of truth)
| Token | Light | Dark | Why |
|---|---|---|---|
| `chrome` (Mica fallback) | #EEF0F3 | #202020 | Mica tint when the backdrop is off |
| `card` (content) | #FFFFFF | #1C1C1C | content is the furthest layer in both modes, like Explorer |
| `ink` primary text | rgba(0,0,0,.894) | #FFFFFF | Fluent TextFillPrimary |
| `ink2` secondary | rgba(0,0,0,.62) | rgba(255,255,255,.786) | dates, sizes, kinds |
| `ink3` tertiary | rgba(0,0,0,.447) | rgba(255,255,255,.545) | section headers, status |
| `ink4` disabled | rgba(0,0,0,.36) | rgba(255,255,255,.363) | |
| `edge` hairline | rgba(0,0,0,.08) | rgba(255,255,255,.08) | card edge, column headers |
| `hover` | rgba(0,0,0,.04) | rgba(255,255,255,.06) | rows and buttons |
| `press` | rgba(0,0,0,.07) | rgba(255,255,255,.09) | |
| `pill` sidebar selection | rgba(0,0,0,.07) | rgba(255,255,255,.08) | |
| `accent` | system accent, darkened until white text ≥4.5:1 | system accent (light variant) | user's Windows colour |
| `sel_inactive` | #DCDCDC | #3A3A3A | Finder's unfocused selection |
| `field` search/rename | rgba(0,0,0,.05) + edge | rgba(255,255,255,.06) + edge | inset, darker than surround |
| tags | #FF453A #FF9F0A #FFD60A #32D74B #0A84FF #BF5AF2 #8E8E93 | same | Finder's tag colours |
| type colours (`fileicons.rs`) | text #5B6B82 · pdf #D93A40 · doc #2F6FED · sheet #1E8E4E · slides #D9591E · archive #A86D14 · image #0B8584 · audio #9B47EC · video #D63C7C · code/data #6E56CF · disk #475569 · other #7A808A | each mixed 22 % toward white | ≥ 3:1 on the card in both modes (tested) |
| code (`Theme::code`) | keyword #6E40C9 · text #0A6640 · number #9A4A00 · comment #5F6B7A · key and tag #0B5CAD · added #1A6B37 · removed #B3261E | #C4A7FF · #7FD4A0 · #F0B070 · #9AA4B2 · #8CC2FF · #7FD4A0 · #FF9A92 | ≥ 4.5:1 on the card and in a block of code (tested); on glass 15 % nearer to black or white. High contrast: the text's own colour, keywords semibold |

## Glass look
The user's choice in Nastavení › Vzhled, next to the classic look; both have light and dark. The sidebar and the content float as panels 8 px from every edge with 14 px corners, over the desktop blurred by Windows. Controls are capsules, menus and sheets blur the window under them. `Theme::glassy` replaces only surfaces; accent, tags and type colours are the classic ones, and so is ink but for `ink3` in dark.

| Token (`theme::Glass`) | Light | Dark | Where |
|---|---|---|---|
| `wash` | rgba(232,238,248,.60) | rgba(17,19,27,.66) | over the whole window, under the panels |
| `panel` | rgba(255,255,255,.52) | rgba(38,41,54,.52) | sidebar |
| `sheet` | rgba(255,255,255,.82) | rgba(22,24,32,.78) | content, dense enough for text over anything |
| `pop` | rgba(250,251,254,.82) | rgba(34,36,47,.86) | sheets, palette, notes: over the blurred window |
| `control` | rgba(255,255,255,.55) | rgba(255,255,255,.085) | toolbar capsules, buttons |
| `field` | rgba(255,255,255,.55) | rgba(6,8,14,.26) | the search field: recessed in dark, its small text needs the contrast |
| `seam` | rgba(20,30,50,.14) | none | hairline around every capsule: over a bright desktop they are white on white |
| `rim` | white .95 / .38 / .70 | white .40 / .09 / .20 | a panel's edge: bright corner, sides, far corner |
| `sheen` | white .34 | white .055 | the top of a panel, fading down |
| `ground` | #E9F0FB → #CFDAEC | #242838 → #12131A | painted where Windows gives no backdrop |
| `card`, `chrome` | #FAFBFE, #EDF1F8 | #1D1F29, #262936 | opaque stand-ins, see below |

The alphas are those of "Vyvážená"; "Klidná" is denser and "Čirá" thinner (`wash`, `panel`, `sheet`). Text keeps 4.5:1 and glyphs 3:1 over a white, black, blue and yellow desktop in all three (every pair is tested in `theme.rs`). `ink3` is .60 in dark glass for that.

- **Controls:** one set of helpers in `paint.rs`: `capsule` (a control's ground), `raised` (the picked tab or segment: brighter, with a small shadow), `track` (a row of segments in a dialog, recessed), `glass_button`. A focus ring follows the capsule.

- **Backdrop:** Windows' `HostBackdropBrush` in the window's own composition tree (`glass.rs`), not DWM's acrylic, which turns flat grey whenever another window is active. A window at the side therefore stays glass; only the glyphs in its toolbar dim, the title does not (nothing weaker is readable over a white desktop).
- **Fallbacks:** transparency effects off in Windows, Remote Desktop or no compositor: the same panels on `ground`. High contrast: always the classic layout in system colours.
- **What stays opaque:** text fields (native `EDIT`), file contents and preview handlers, and the whole Quick Look window. A handler paints into a redirected window, and glass behind such a window comes out black as soon as Windows drops the backdrop, so Quick Look wears the opaque stand-ins.
- **No colour of its own under small parts:** a surface has no single colour here, so nothing may paint "the background" to hide something. Tag dots part with a real gap, names under a pinned group header are clipped.
- **No live screen capture.** Lens effects as in Apple's glass need the picture behind the window, that is a capture session running all the time: it costs the processor and tens of megabytes of video memory whenever something moves behind, and hides the window from screenshots and shared screens. fm never reads the screen.

High contrast: system colours (`COLOR_WINDOW`, `COLOR_WINDOWTEXT`, `COLOR_HIGHLIGHT`, `COLOR_HIGHLIGHTTEXT`, `COLOR_BTNFACE`, `COLOR_GRAYTEXT`), no Mica, 2 px focus rings. A faint fill does not show there, so what has only that elsewhere (the track of a slider) gets a 1 px outline.

**Type:** Segoe UI Variable (Text ≤ 14 px, Display above), fallback Segoe UI; Phosphor Icons 2.1.1 (MIT, bold; fill for the selected place) for every glyph except the caption buttons, which stay Segoe Fluent; Cascadia Mono for text previews. Scale (≈1.2): 11 caption · 12 small · 13 body · 14 sidebar · 15 title · 20 heading · 28 display; page labels 12/96 of the icon, semibold. Weights 400 / 600 only. Grayscale antialiasing everywhere (Finder-like, works on Mica).

**Metrics (at 100 %):** spacing base 4. Toolbar 52. Sidebar 208 (160–320, resizable), rows 32 (drives 40), icons 18, text 14, dividers 17 (1 px line, 16 px side margins), pill radius 6, inset 8. Toolbar glyphs 16, search 14. List rows 26 (Nízká 22, Vysoká 34), icon 16, capsule inset 8, radius 6. Column header 28. Path/status bar 28. Icon view tiles 64/96/128 px icons. Card radius 8. Buttons 32×28, radius 6. Hit areas ≥ 28 × 28, tag dots 24 × 24.

**Text size:** Windows' setting (100–225 %) enlarges everything in the window, as web pages do, so rows, fields and sheets keep their proportions; at most until the smallest window (420 × 320) fills the monitor. `--render` never reads it; `--text 1.5` shows it.

**Results and errors:** a small card over the bottom of the list, 3.5 s for a result, 9 s with a warning sign for an error, a click puts it away. Screen readers are told. The status bar keeps to counts.

**Depth:** borders-only plus tonal surfaces (Windows 11). In the classic look only sheets, menus and notes cast a shadow inside the window; DWM supplies window and Quick Look shadows.

**Scroll bars:** drawn over the content, so they take no room: thin while their area scrolls or the pointer comes near, wider under it, gone 1.2 s later. High contrast keeps them solid.

**Motion:** every action shows its result in the next frame. Only a whole notch of the wheel glides (120 ms) and scroll bars fade (180 ms); neither when animations are off in Windows. Sheets do not fade in either: their text fields are native windows, which cannot fade along with the drawing.

**Pointer over the list:** a row does not light up under it, on purpose: the list stays quiet, and the only fill in it is the selection. What a row offers under the pointer is shown by the thing itself (a check box when they are on, a tooltip for a name cut short). Buttons, the sidebar and the column headers do answer to the pointer.

**Names side by side** ("Názvy", `names.rs`): rows as in the list, columns as wide as the longest name (112–320 px, at least 200 when grouped), scrolling sideways. A selected item is a capsule of its own column, never of the whole width. A group's header keeps to the left edge while its columns go by.

**Check boxes** (off by default, `boxes.rs`): in rows before the icon, which moves in by 22 px, so nothing jumps when one appears; in icons, tiles and the gallery at the icon's top left corner. Empty under the pointer and on the keyboard's item, ticked on what is selected, in the selection's own two colours. The square is the one of the duplicates.

**Coloured names** (off by default): the blue and green of code in the preview, checked against the card, its stripe and hover. On a selected item and in high contrast a name has the colour of any other.

**Filter in a header** (`sieve.rs`): nothing until the pointer is on a header; then a caret at its right end, and the arrow of the sorting in a right-aligned column makes room. While a filter holds, three short lines in the accent colour stand there and in the bottom bar, where the count becomes a pill with ✕. The list under the header is the app's popover with the square of the check boxes and quiet counts at the right edge.

**The list of columns** is the command palette with squares: those shown first, then what people look for, then the rest by name; a tick changes the list behind it at once and the palette stays.

**Words:** Czech, sentence case, verbs on actions ("Nová složka", "Přesunout do koše"), Windows names for Windows things ("Koš", "Vlastnosti").
