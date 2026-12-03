# Kinora website

Software · A free, open-source media player and photo viewer for desktop. The home page helps visitors decide whether to try it. The guides help them install it, use it, and understand how it works.

## Direction

Use warm paper in light mode and near-black in dark mode. The Kinora mark and a single amber download action carry the identity. The home page opens with a plain definition and a large, uncropped view of Cinema. Below it, a split Watch Together section and a short feature index let visitors explore at their own pace. Guide pages pair a short, answer-first introduction with a section index where it helps. Screenshots show the app at a useful size. Comparisons, package choices and shortcuts use tables or rows with simple rules.

- **Type.** Self-hosted Manrope, 400–800. Body at 16 px with 1.65 line height, labels at 14 px, and introductory copy at 17–20 px. Headings step from 20–23 px to 27–40 px. Guide titles use 36–64 px and the home title uses 39–78 px. Use a system mono stack for commands, versions, and keybindings. Limit prose to about 66 characters per line.
- **Spacing.** Use a 4 px base with 8, 12, 16, 24, 32, 48, 64, 80 and 96 px steps. Keep related labels and actions close. Separate the main sections with fluid 48–96 px spacing and a thin rule.
- **Grid.** A shared 1184 px content width and fluid 20–48 px side gutters. The header, home image, sections and footer share these edges. Wide guides use a narrow section index alongside the content. Stack at narrow widths, keep the original reading order, and contain wide tables and commands in keyboard-focusable scroll regions.
- **Components.** A wordmark, link navigation, an amber primary button, outlined secondary buttons, simple ruled lists, native disclosures and unadorned 16:10 screenshot frames with 8 px corners. Use inline SVG for functional arrows and the local logo for the brand. Put release and platform status next to the relevant action.
- **Motion.** Up to 150 ms for hover color, border or underline changes. Native disclosure is immediate. Reduced motion removes transitions. Sections and their contents render in place.
- **Voice.** Name the thing in the heading, answer the question in the first sentence, then give specifics from the project docs. Use instructions such as “Run the MSI” and “Approve the request”. State package architectures, distinguish planned mobile apps from desktop availability, and give measured performance only with its conditions. Keep repeated facts to the places where they help readers act.

| Token | Light | Dark |
| --- | --- | --- |
| Canvas | `#f8f7f4` | `#151513` |
| Surface | `#eeece6` | `#201f1c` |
| Foreground | `#24221e` | `#f3f0e9` |
| Muted text | `#59554c` | `#b9b2a5` |
| Divider | `#d9d5cc` | `#3a3730` |
| Strong border | `#898174` | `#827969` |
| Amber link and focus | `#825020` | `#f2b661` |
| Amber button | `#efb35f` | `#f2b661` |
| Button text | `#261a0e` | `#261a0e` |

## Maintenance and checks

GitHub Pages serves `website/` as static files under `/kinora/`. Use relative navigation and asset paths. Only the error page uses `/kinora/` paths because it can be served at any depth. Keep canonicals, share metadata, structured data, sitemap and both LLM files aligned with the visible pages. Keep each structured FAQ answer identical to its visible answer. The first public release is v0.1.0-beta. Release discovery can update the download controls and release status from GitHub. The HTML alone provides install instructions and links to releases.

When updating app captures, replace both WebP sizes in `website/assets/img/shots/`. Use the Cinema capture and Kinora mark in the 1200 × 630 share image at `website/og-image.png`, and keep the share-image alt text current. The [poster and social preview](poster/README.md) use the same app captures. Keep full media credits in [the Features credits section](../website/features/index.html#credits) and update its short footer reference if needed.

Review the three design checklists on the rendered site. Check for a clear product definition and action, aligned edges, useful screenshots, concise copy, visible keyboard focus, 44 px controls, AA contrast in both themes, contained tables, reduced motion, and mobile navigation with and without JavaScript. Review for decorative effects, repeated card grids, filler labels, unsupported claims and needless repetition. Run the Pages HTML, link and JSON-LD checks and inspect the responsive layouts from 320 px through 2560 px.
