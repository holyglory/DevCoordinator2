# Final localization and capture-review handoff — 2026-09-26

final result: passed

## Selected target and current implementation

- Approved source target: retained Coordinator sketch `sf402bd6a8359364d`, set `Sketch set selection UI directions`, titled `Option 3 - Focused comparison drawer`, decision `keep` revision 3. The retained source record reports SHA-256 `22f454e5f26d3294a7594d6c3835c49df385fa4317e2825a22818bc06d8eae3d` and source dimensions 1028 × 1529.
- Source image opened for this comparison: `design-qa/sketch-annotation/approved-option-3.png` (1263 × 1246 pixels).
- Fresh implementation capture: `/var/tmp/dc2-localization/fresh-sketch-implementation-dark-1263x1246.png` (1263 × 1246 pixels, CSS viewport 1263 × 1246, device scale 1).
- Paired comparison: `/var/tmp/dc2-localization/fresh-sketch-source-vs-implementation.png`.
- Implementation route: `#/sketches/r250e950109d97973?set=Sketch%20set%20selection%20UI%20directions&sketch=sf402bd6a8359364d`, dark theme, real Coordinator sketch records and repository data.

The implementation keeps the selected focused comparison structure: a persistent Console shell, the set-review heading and option count, a central evidence canvas with annotation tools, a right decision/details and comment panel, and the option strip below. The source uses illustrative A4 content; the implementation shows the current retained sketch content and real repository names, which is the required truthful data deviation.

## Step-linked audit

1. **Open the selected set and option** — pass. The route loads the retained set, selected option, decision state, and image without a loading or error surface.
2. **Review the comparison canvas** — pass. The central image, viewport/full-page controls, annotation toolbar, and option navigation remain visible and usable.
3. **Inspect decision and comment context** — pass. Keep/Reject/Undecided, generation record, capture details, comment target, and Post comment controls are present in the review context.
4. **Change and preserve review state** — pass. The existing rendered journey covers selection, annotation creation, save failure and retry, reload persistence, deletion, focus, and narrow layouts. The repaired evidence journey passes 185/185 checks in both themes at 1280, 1239, 927, and 390px.

## Fidelity and findings

- **Typography:** Console type hierarchy, compact operational labels, native-language strings, and small evidence metadata remain readable; no P0–P2 issue.
- **Spacing and layout:** The shell, evidence board, right inspector, and option strip preserve the selected hierarchy. The repaired responsive breakpoint keeps the narrow bottom-sheet control visible and prevents the closed inspector from occupying the desktop grid.
- **Colors and tokens:** Existing dark/light Console tokens, focus rings, decision colors, and annotation colors are reused; no contrast or theme contradiction was found in the checked journeys.
- **Image and asset fidelity:** Retained sketch images and existing Tabler controls are used; no placeholder or hand-drawn replacement appears.
- **Copy and content:** Decision labels, capture facts, comments, and locale strings describe real state. Illustrative source text is not copied into live records.

The first integrated comparison had one P1 usability issue: at narrow widths the full Console verifier clicked the desktop Details control while the open inspector covered it. The fix routes narrow close actions through the visible mobile inspector toggle and aligns the JavaScript content breakpoint with the CSS viewport breakpoint. A second verifier correction scopes retained-image assertions away from the language selector's real flag images. Fresh focused evidence after these fixes has no actionable P0, P1, or P2 finding.

## Verification evidence

- Enabled catalog validation: 47 locales, 1,293 source messages, zero errors.
- Focused localization/runtime/workspace/static checks: 15 tests passed.
- Focused evidence layout: 185 checks passed, zero failures.
- Fresh paired source/implementation comparison inspected at matching 1263 × 1246 pixels.
- Full Console candidate run and final Rust workspace validation are required before release publication; their receipts are recorded with the final handoff.

## Evidence limits and accepted deviations

The source is an ideation image rather than a pixel-level specification for live data, repository chrome, or every responsive state. The current implementation uses real Coordinator records and the established Console shell; those differences are intentional and preserve the selected product decision. Screenshots do not establish complete accessibility compliance; keyboard, persistence, error, retry, deletion, and responsive behavior are covered by rendered journeys.

## Final checklist

- [x] Selected source target and decision resolved from Coordinator records.
- [x] Fresh implementation capture and paired comparison inspected.
- [x] Typography, spacing, tokens, assets, copy, responsive behavior, and interaction states reviewed.
- [x] No actionable P0, P1, or P2 finding remains.
- [x] Rendered interaction verification covers the repaired surface.
- [x] `final result: passed`.

# Historical language selector audit — superseded

final result: historical

## Source and implementation

- Source visual truth: Coordinator-retained sketch `s3bb42e5e6bb75208` in batch `kb6fd7388b447ab70` (the source image was captured from the selected Product Design result); selected by the owner under `DC2-LOCALIZATION-MENU-20260923`.
- Fresh implementation capture: `/var/tmp/dc2-localization/audit-exact-final/translated-uk-dark-1487.png`.
- Paired comparison: `/var/tmp/dc2-localization/audit/option1-vs-implementation.png`.
- Both are 1487 × 1058 pixels at CSS viewport 1487 × 1058 and device scale 1; no density normalization was needed.
- State: Plan route, dark theme, selected repository, language menu open, browser preference and supported languages visible.

## Step-linked audit

1. **Open the language control — healthy.** The globe button remains in the header, keeps the current route visible, and has an accessible current-language name.
2. **Browse Recent and All languages — healthy.** Search, browser-preference labeling, dual current/native names, one-to-three country flags and selected state are visible.
3. **Use the menu at the target desktop viewport — healthy.** The anchored panel stays inside the viewport and preserves the existing Console surfaces.
4. **Change language and preserve work — healthy.** Fresh rendered verification covers route preservation, a filled dialog draft, focus restoration, reload persistence, browser-language reset, failed-fragment fallback and narrow layout.

## Findings and accepted deviations

- No actionable P0, P1 or P2 finding remains in the selector journey.
- The implementation menu is wider than the source mockup because the owner added native labels, browser-preference status and up to three flags per language. This is an intentional requirement-backed deviation.
- The current Console uses its approved responsive hamburger shell at this viewport, while the generated source shows inline navigation. This preserves `DC2-2026-08-30-CONSOLE-NAVIGATION-SHELL` and the existing responsive navigation decision; no new navigation system was introduced.
- The underlying Plan data differs from the illustrative mockup because the implementation renders real fixture/API data. This is expected and preserves truthful product behavior.

## Required fidelity surfaces

- **Typography:** existing Inter/system fallback, compact header hierarchy, native-script labels and accessible names remain readable.
- **Spacing:** right-aligned menu, bounded viewport placement, scrollable results and compact header controls remain contained.
- **Colors/tokens:** existing light/dark Console tokens are reused; selected rows and focus rings retain semantic contrast.
- **Assets:** flags are locally hosted licensed SVG assets; the existing Tabler globe icon is used; no raster or CSS-drawn replacement was introduced.
- **Copy/content:** current and native names, browser preference, fallback state and country names are product messages; repository names, task text, comments, logs and evidence remain user data.

## Evidence

- Fresh rendered localization verification: 201 checks, zero failures for Ukrainian at desktop, tablet and mobile themes, including modal-draft preservation.
- Fresh rendered verification artifacts exist for the earlier locale batch, but the 2026-09-24 content review found mixed-language messages in those catalogs and withdrew them from the menu pending rewrite. Current admission is limited to Ukrainian and Czech (313 checks each, zero failures) plus English.
- Complete Console state matrix: 1,421 checks, zero failures after making translated checks case-insensitive and adding the initial loading surface.
- Focused locale/runtime tests: 12 tests passed; edge suite: 22 tests passed.
- Final exact-size audit journey: 79 checks, zero failures at 1487 × 1058 after the Health merge.
- Evidence limits: screenshots cannot prove full accessibility compliance; keyboard, persistence, error recovery and draft preservation are covered by the rendered interaction checks.

## Remaining rollout

Historical rollout snapshot: English, Albanian, German, French, Dutch, Czech, Danish, Swedish, Italian, Norwegian Bokmål, Norwegian Nynorsk, Polish, Portuguese, Spanish, Ukrainian, Russian, Simplified Chinese, Traditional Chinese, Japanese, Korean, Bulgarian, Bosnian, Croatian, and Serbian Latin/Cyrillic were enabled in that interim snapshot. Montenegrin Latin/Cyrillic were then withdrawn after donor-language defects were found. The final current-state result is recorded at the top of this report.

---

# Performance page design QA

final result: passed

Reviewed September 22, 2026 against displayed option 3, retained sketch sbc120f9c414a685f in batch k611f361cacec5556 (decision DC2-PERFORMANCE-PAGE-OPTION3-20260922).

## Comparison and findings

Source visual truth: console/design-reference/performance-option-3.png, also retained by Coordinator. The source and /var/tmp/dc2-performance-work/selected-reference-comparison-3.png were opened together as a paired comparison at 1487 × 1058 pixels, CSS viewport 1487 × 1058, density 1. Both represent the light theme with a selected review. The fixture numbers differ deliberately from the concept; they are test examples, not live measurements.

The final layout preserves the two token distributions, outcome composition table, review history and adjacent reader. The existing repository sidebar and navigation remain as required by the implementation plan. Overall repository totals remain visible while the selected review changes chart scope. These approved product constraints account for the additional repository context and separate overview/review totals.

- Typography: existing Inter, compact operational weights and sizes, readable hierarchy, and intact wrapping. Exact numerical values are available alongside the infographics.
- Spacing: aligned wide-screen summary, ruled outcome/history rows, and bounded panels. Narrow outcome rows use the available width; the reader follows its selected history row.
- Colors: shared light/dark tokens, teal actions, distinct chart colors, and semantic disposition colors; formal contrast and theme checks pass.
- Assets: existing Console icons and wordmark are retained. Charts are live data graphics, not substitutes for raster artwork. No decorative imagery is required by this design.
- Copy: labels describe repository totals, scoped measurements, dispositions and evidence. Missing attribution and unavailable measurements remain explicit.

No actionable P0/P1/P2 visual finding remains. Full-view captures and the native-resolution chart, row, reader and dialog regions were readable without a separate cropped comparison.

## Iterations and verification

The first comparison found that a separate summary row displaced history. It was compacted beside the heading on sufficiently wide containers. Manual narrow-screen review then found an anonymous table column squeezing outcome names. The table now lays out full-width rows, and the rendered journey asserts a readable outcome-name column. Both fixes were recaptured and reviewed.

Final formal evidence: /var/tmp/dc2-performance-work/formal-light-complete and formal-dark-complete. Twelve exact route/state/viewport cells (overview, selected review, custom dates; 1440 × 1024 and 390 × 844; both themes) passed with zero critical findings. All 24 viewport/full-page screenshots were inspected. Both manual-review manifests contain six passes and zero gaps. The focused interaction pass at 1440, 1239, 927 and 390 pixels passed 203 checks, including focus, range cancellation, pagination, revisions, navigation, failure recovery and access. No page JavaScript error was observed.

Live verification is retained separately in /var/tmp/dc2-performance-work/live-initial.json and the final live verification receipt. The live source has partial coverage; the interface does not convert the missing environment to zero. Existing unrelated screenshot-review regressions are tracked separately as p6eb962256c0f2445, with a canonical-checkout reproduction.

## Implementation checklist

The selected layout, responsive correction, exact-value access, working controls, theme checks and visual review are complete. Publication and live decision-link verification are recorded in the task's delivery evidence.

---

# Console Option 3 design QA

Final result: passed

Reviewed September 5, 2026 against the approved Option 3 light and dark
references. Scope: the shared Console visual language, unified Tests results,
progressive disclosure, and discoverability of retained earlier screenshots.

## Reference comparison

Rendered both themes at the reference size, 1456 × 1080. The implementation
preserves the graphite navigation, teal emphasis, unified ruled results,
expandable run information, and secondary technical disclosures. It deliberately
retains real account controls rather than the reference's illustrative avatar,
uses compact operational typography, and represents actual running/error states
rather than copying the mockup's example outcomes. No “Needs attention” section
is present. Fixture names and counts are isolated to browser tests.

## Verification

- Complete Console interaction suite: 1,681 checks, zero failures.
- Focused theme, disclosure, historical provenance, mobile geometry, and recovery
  suite: 179 checks, zero failures.
- Formal rendered matrix: 15 templates/routes × two themes × desktop/narrow,
  60 cells, zero critical findings. Reviewed all 120 viewport/full-page captures
  in paired contact sheets, with additional full-resolution Tests and narrow
  evidence-viewer inspection. The 90 nonblocking warnings include intentional
  horizontal scrolling in existing dense operational tables.
- Formal performance budget: TTFB below 50 ms and LCP below 800 ms on the local
  fixture/proxy topology. These are test-surface measurements, not public-network
  production latency claims.
- Rust workspace: 443 tests passed. Edge integration and static cache/font
  checks passed. Existing Console interactions remain covered; synthetic fixtures
  do not establish the live repository's screenshot count.

## Evidence and boundaries

Private cold artifacts: `/tmp/dc2-shared-theme-verified-console/report.json`,
`/tmp/dc2-shared-theme-focused-ready/report.json`, and
`/tmp/dc2-shared-theme-formal-ready/manual-review.json`. Reference-aligned rendered
captures are `reference-light.png` and `reference-dark.png` in that formal run
directory. These local artifacts are not application content or a completion
ledger. Deployment and real retained-evidence proof are separate operational
acceptance steps; this report records the frozen source design review.

---

## Prior design reviews

# Grouped workers and available deployment usage design QA

final result: passed

## Comparison target

- Source visual truth: the two owner-marked live Deployments screenshots supplied with this request at 1526 × 876, showing one expander on every worker and a false **Not connected in all environments** Usage value for a project with available measurements.
- Browser-rendered implementation: expanded desktop `/var/tmp/dc2-workers-usage.gpYU0z/formal-web-ui-verification-uiZPGJ/screenshots/cell-0002-grouped-workers-and-available-usage-owner-desktop-viewport.png`, collapsed desktop `cell-0007-grouped-workers-and-available-usage_workers-collapsed-owner-desktop-viewport.png`, and the mobile/breakpoint pairs in the same screenshot directory.
- Desktop CSS viewport: 1526 × 876 at device scale factor 1; mobile: 390 × 844; exact responsive boundary: 619/620/621 × 900. No crop, frame, or density conversion was used.
- State: dark Deployments dashboard with the marked project first, two workers, mapping-pending 24-hour usage that resolves to real measured totals, and an independently expanded sibling repository.
- Full-view comparison: the implementation preserves the repository-level collapse control and complete worker facts, removes every row-level expander, adds one labelled Workers disclosure with a factual count, and replaces the false setup result with the project’s measured usage.
- Focused comparison: expanded and Workers-collapsed states were inspected at all five widths so the collection-level control, summary grid transition, complete worker rows, and sibling isolation remain legible.

## Findings

- No actionable P0, P1, or P2 issue remains.
- Individual worker expanders are gone. One **Workers** disclosure per repository hides or restores every row together and keeps the exact count visible.
- A mapping-pending Usage card begins with **Loading usage…**, resolves the exact authorized project once, and updates only its card to measured totals without repainting the page or moving focus.
- Genuine no-measurement, source-failure, and access-required states remain unchanged and do not trigger a repository detail read.
- Five automated low-initial-visibility warnings reflect complete worker rows continuing below a finite first viewport. Every reviewed screenshot keeps the selected project, measured Usage, Workers heading/count, and disclosure immediately recognizable; no content is clipped, overlapped, or unreachable.

## Required fidelity surfaces

- Fonts and typography: the existing system stack, weights, repository headings, facts, badges, and action labels are preserved. **Workers** and its count use the same compact operational hierarchy as the surrounding section.
- Spacing and layout rhythm: the Workers header creates one calm boundary between the six summaries and the row collection. Desktop stays in the established six-column/worker grid; 620 px and below uses the existing labelled summary and worker layouts.
- Colors and visual tokens: all surfaces, borders, status colours, links, focus treatment, and disclosure controls reuse the Console tokens. No new decorative palette, gradient, or effect was introduced.
- Image quality and asset fidelity: this surface contains no raster imagery. Both disclosure levels use the repository's existing official Tabler chevron assets; there is no handcrafted SVG, CSS icon, emoji, or placeholder.
- Copy and content: **Workers**, the factual count, **Collapse workers**, **Expand workers**, **Loading usage…**, measured tokens/requests, and environment coverage all describe real state. No source identity or private environment detail appears.
- States and interactions: repository and Workers collapse remain independent; pointer, Enter, Space, sibling isolation, same-session rerender preservation, lifecycle controls after restore, pending-to-measured Usage, focus retention, unobserved, source-failed, denied, wide, narrow, and breakpoint variants are exercised through the rendered UI.

## Browser evidence

- Complete merged-source Console matrix: 1,679 checks, zero failures in `/var/tmp/dc2-workers-usage.gpYU0z/merged-console-final/report.json`.
- Focused merged interaction inventory: 333 checks, zero failures in `/var/tmp/dc2-workers-usage.gpYU0z/merged-focused/report.json`.
- Formal run `formal-web-ui-mtmq0rvy-d2740e86`: 10/10 expanded/Workers-collapsed cells at 390, 619, 620, 621, and 1526 px; zero critical findings, five reviewed low-initial-visibility warnings, and passing coverage.
- All twenty final viewport/full-page images were inspected; ten pass decisions and zero gaps were finalized in `/var/tmp/dc2-workers-usage.gpYU0z/formal-web-ui-verification-uiZPGJ/manual-review.json`.
- Browser console and network failures: none in the complete or focused passes.

## Comparison history

1. The owner identified that collapsing one worker had no meaningful dashboard use and that the project’s Usage card contradicted the available Usage destination.
2. The first product pass removed row controls, introduced one Workers disclosure, and hydrated only mapping-pending usage. Its focused test initially read stale populated DOM because identical-hash navigation did not reload; the harness now performs real state reloads, and the merged 333-check interaction pass is green.
3. The first formal run used a stale fixture process whose repository order displaced the target project and forced the action to scroll. A current-source fixture and fresh complete formal run passed; one preceding cold-start TTFB outlier did not repeat.

## Implementation checklist

- [x] Remove every individual worker expander.
- [x] Add one labelled, counted Workers disclosure per repository.
- [x] Preserve independent repository and Workers state through rerenders.
- [x] Resolve available mapping-pending Usage in place without routine per-project scans.
- [x] Preserve genuine missing, failure, permission, privacy, and lifecycle behavior.
- [x] Verify the owner viewport, mobile, and exact responsive boundary.

## Follow-up polish

- No follow-up is required for the two requested dashboard corrections.

---

## Archived prior design QA

# Infinite scrolling and highlighted test-log viewer design QA

final result: passed

## Comparison target

- Source visual truth: the owner-marked live Tests screenshot supplied with this request, plus the same 1095 × 876 current-source reproduction at `/tmp/dc2-infinite-logs-source-1095.png`.
- Browser-rendered implementation: highlighted raw output at `/tmp/dc2-infinite-logs-highlighted-1095.png`, formatted JSON-lines at `/tmp/dc2-infinite-logs-structured-1095.png`, and the 390 × 844 structured mobile view at `/tmp/dc2-infinite-logs-structured-390.png`.
- Source and desktop implementation CSS viewport: 1095 × 876 at device scale factor 1; mobile comparison: 390 × 844 at device scale factor 1. No crop, density conversion, or device frame was used.
- State: dark Console Tests page, retained long raw output with an earlier cursor, plus valid JSON-lines and whole-JSON streams.
- Full-view comparison: `/tmp/dc2-infinite-logs-before-after.png` places the same raw-log source and implementation together. The dialog structure and bounded-log trust boundary are preserved while the manual paging control disappears and useful output gains visual hierarchy.
- Focused comparison: all raw, JSON-lines, and whole-JSON readers were inspected separately at 390, 719, 720, 721, and 1095 px because the toolbar changes composition at 720 px.

## Findings

- No actionable P0, P1, or P2 issue remains.
- The owner-reported manual-paging defect is removed: reaching the top loads the next bounded earlier page automatically, preserves the exact visible line, and eventually shows **Start of output**. Short pages fill only until scrollable or exhausted.
- Raw numbers, timestamps, keys, strings, booleans, failures, warnings, and success terms are visually differentiated without altering the source coordinates. Valid JSON and JSON-lines are indented and receive an explicit format badge.
- Hostile tags and event attributes remain inert literal text. A continuation error leaves already visible output in place and offers one exact retry instead of resetting the reader.
- Five automated visibility warnings describe raw content above the deliberately bottom-positioned newest-output viewport; three scroll-topology warnings describe the expected page plus inner log reader on narrow screens. All related viewport and full-page captures were inspected and show reachable content without clipping or overlap.

## Required fidelity surfaces

- Fonts and typography: the existing system UI hierarchy is preserved; the reader uses the established monospaced face with increased line height, disabled ligatures, stable whitespace, and distinct but non-decorative syntax colours.
- Spacing and layout rhythm: the output remains the dominant dialog region. Search and failure actions stack at 720 px and below, return to an inline toolbar at 721 px, and never displace or cover the reader.
- Colors and visual tokens: syntax accents reuse the Console's blue, green, amber, red, cyan, violet, and muted text tokens on the existing navy surface. Every sampled token class passed contrast measurement; there is no gradient or new decorative language.
- Image quality and asset fidelity: the log reader contains no raster imagery and introduces no icon asset, handcrafted SVG, CSS drawing, emoji, or placeholder.
- Copy and content: **Start of output**, **Jump/Refresh latest**, the format badges, stable line ranges, and one retry state describe real reader state. There is no paging instruction or numeric coordinate field in the ordinary journey.
- States and interactions: top-boundary loading, repeated continuation, short-page fill, anchor preservation, latest return, search/failure continuation, stream switching, active refresh, continuation failure/retry, live-row replacement, close/focus return, structured formatting, hostile markup, and responsive variants are exercised through the rendered UI.

## Browser evidence

- Complete frozen-candidate Console matrix: 1,672 checks, zero failures in `/tmp/dc2-infinite-logs-console-final-merged/report.json`.
- Focused merged Tests/log interaction inventory: 326 checks, zero failures in `/tmp/dc2-infinite-logs-merged-focused/report.json`.
- Formal run `formal-web-ui-mtm3f78l-c39ddd7e`: 15/15 exact raw/JSON-lines/whole-JSON cells at 390, 719, 720, 721, and 1095 px; zero critical findings, eight reviewed intentional scroll/initial-position warnings, and passing coverage.
- All thirty final viewport/full-page images were inspected; fifteen pass decisions and zero gaps were finalized in `/tmp/formal-web-ui-verification-TVedif/manual-review.json`.
- Browser console and network failures: none in the complete or focused passes.

## Comparison history

1. The source required a visible **Load earlier output** action and rendered every line as flat monochrome text.
2. The first continuous-reader implementation exposed a real anchor bug: prepending relative to scroll height could shift the exact line being read. The reader now measures the first visible row before the request and restores that same DOM anchor after insertion.
3. The combined live-refresh pass found focus sampling could race a Tests rerender. Close now resolves the current replacement action by run identity, and verification waits for the observable focus result. A fresh complete Console pass and final formal review found no remaining P0/P1/P2 issue.

## Implementation checklist

- [x] Remove the earlier-output paging control from every reader state.
- [x] Load bounded earlier and result pages at the appropriate scroll boundary.
- [x] Preserve the exact reading anchor and avoid duplicate/cascaded requests.
- [x] Highlight useful raw tokens and format valid JSON/JSON-lines.
- [x] Escape every source token and preserve stable source-line ranges.
- [x] Keep latest, search, failure, refresh, retry, and focus recovery working.
- [x] Verify mobile, desktop, and the exact responsive boundary.

## Follow-up polish

- No follow-up is required for the requested log-reader correction.

---

## Archived prior design QA

# Collapsible deployment dashboard design QA

final result: passed

## Comparison target

- Source visual truth: the four owner-marked live Deployments screenshots supplied with this request, plus the same-state current-source reproduction at `/tmp/dc2-collapse-dashboard-source-1095.png`.
- Browser-rendered implementation: expanded `/tmp/dc2-collapse-dashboard-focused-2/deployments-1095.png`, repository collapsed `/tmp/dc2-collapse-dashboard-focused-2/deployments-1095-repository-collapsed.png`, deployment collapsed `/tmp/dc2-collapse-dashboard-focused-2/deployments-1095-deployment-collapsed.png`, and mobile equivalents in the same directory.
- Source and implementation CSS viewport: 1095 × 876 at device scale factor 1; mobile comparison: 390 × 844 at device scale factor 1. Full-page heights differ because the added factual summary rows make the expanded implementation taller and collapsing makes selected sections shorter; width and density were not normalized or cropped.
- State: dark Console Deployments dashboard with two repository groups, healthy/degraded deployments, expanded Test and Health summaries, plus each requested collapsed state.
- Full-view comparison: `/tmp/dc2-collapse-dashboard-before-after.png` places the same-state source and expanded implementation together. The existing repository-first structure, status hierarchy, operational color, responsive grid, links, and lifecycle controls are preserved; only the requested density controls and factual Test/Health detail are added.
- Focused comparison: the repository header, individual deployment header, Tests card, and Health card were inspected in the owner-reported viewport. Separate 390 px and 619/620/621 px captures verify the changed stacked composition and collapse controls where the full-view comparison is too small to judge precisely.

## Findings

- No actionable P0, P1, or P2 issue remains.
- Repository collapse keeps the repository name, identity, deployment count, overall condition, and restore control visible. It hides only that repository's summaries and deployments; every sibling remains unchanged.
- Deployment collapse keeps the deployment name, immutable identity, state/health badges, and restore control visible. Routing facts and lifecycle actions return on expansion.
- Tests now shows the selected run's proof type, start recency, tier, elapsed time, and combined observed output. Health now shows current CPU, memory, storage, and deployment count. Missing and restricted data produce no synthetic details.
- Ten formal warnings report low initial visibility for the intentionally compact collapsed region. The reviewed screenshots show the selected identity/status row exactly as requested; no content is clipped, obscured, or unreachable.

## Required fidelity surfaces

- Fonts and typography: the existing system font stack, weights, monospaced identities, compact facts, wrapping, and operational hierarchy are preserved. New facts use smaller optical weight than the primary status and remain readable at every sampled width.
- Spacing and layout rhythm: the 1095 px summary remains a balanced 3-by-2 grid; Test and Health use an aligned two-column fact grid. Collapse toggles align at the right edge of repository headers and beside deployment identity. Mobile uses labelled stacked sections with 38 px controls and no document overflow.
- Colors and visual tokens: all new controls and facts reuse the Console's navy/slate panels, cool borders, blue focus/link color, green healthy/running, amber attention, and red unhealthy tokens. No decorative palette or new visual language was introduced.
- Image quality and asset fidelity: this dashboard contains no raster imagery. Collapse controls use the repository's existing official Tabler chevron assets; no handcrafted SVG, CSS drawing, emoji, gradient, or placeholder was introduced.
- Copy and content: labels state the real concepts—Tier, Elapsed, Output, CPU, Memory, Storage, and Deployments—and every value comes from the existing repository-attributed APIs. Collapse labels include the exact project or deployment for assistive technology.
- States and interactions: repository and deployment expand/collapse, mouse, Enter, Space, independent sibling state, same-session rerender preservation, lifecycle actions after re-expansion, summary continuations, missing/restricted facts, and responsive variants are exercised through the rendered UI.

## Browser evidence

- Complete frozen-candidate Console matrix: 1,659 checks, zero failures in `/tmp/dc2-collapse-dashboard-console-release/report.json`.
- Focused interaction inventory: 315 checks, zero failures in `/tmp/dc2-collapse-dashboard-focused-2/report.json`.
- Formal run `formal-web-ui-mtm0yz1n`: 15/15 exact expanded/repository-collapsed/deployment-collapsed cells at 390, 619, 620, 621, and 1095 px; zero critical findings, ten reviewed intentional compact-region warnings, and passing coverage.
- All thirty final viewport/full-page screenshots were inspected; fifteen pass decisions and zero gaps were finalized in `/tmp/formal-web-ui-verification-qDKHVa/manual-review.json`.
- Browser console and network failures: none in the complete or focused passes.

## Comparison history

1. The source and owner comments identified four gaps: repositories could not collapse, individual local deployments could not collapse, and Tests/Health left useful API-backed facts out of large summary cards.
2. The first implementation added independent controls and factual details. Focused desktop/mobile review found the structure readable and all interactions working.
3. The first formal run found that icon-only toggles were not explicitly recognizable as continuation anchors. The exact controls received the verifier's semantic anchor marker. A fresh complete run passed; the remaining low-visibility warnings are the deliberate effect of collapsing, confirmed in all thirty screenshots.

## Implementation checklist

- [x] Collapse and expand each repository independently.
- [x] Collapse and expand each managed or observed deployment independently.
- [x] Preserve identity and condition while detail/actions are hidden.
- [x] Keep collapse choices through same-session page rerenders.
- [x] Add factual Test and Health detail without new backend or cross-repository data.
- [x] Preserve every continuation and lifecycle control when expanded.
- [x] Verify wide, mobile, and exact responsive-boundary states.

## Follow-up polish

- No follow-up is required for the four requested dashboard changes.

---

## Archived prior design QA

# Readable test-log viewer design QA

final result: passed

## Comparison target

- Source visual truth: `/tmp/dc2-log-reader-before-dialog.png`, a fresh 1095 × 876 reproduction of the owner-marked live dialog. It matches the supplied browser evidence: no output is shown, technical metadata dominates, and reading an exact portion requires numeric inputs.
- Browser-rendered implementation: `/tmp/dc2-log-reader-final-1095.png`; narrow implementation: `/tmp/dc2-log-reader-final-390.png`.
- Source and desktop implementation pixels/CSS viewport: 1095 × 876 at device scale factor 1. Narrow pixels/CSS viewport: 390 × 844 at device scale factor 1. No crop, density conversion, or device frame was used.
- State: dark Console Tests page, first run's retained error-output stream, log dialog open, newest output loaded, technical details collapsed.
- Full-view comparison: `/tmp/dc2-log-reader-before-final.png` places the same-state source and final implementation together. The final view preserves the Console shell and tokens while replacing the narrow metadata/form card with a large text-first reader.
- Focused comparison: the full-view pair keeps all log controls and output legible at original resolution. The narrow capture and the exact 719/720/721 formal captures were reviewed separately because the toolbar changes composition at that boundary.

## Findings

- No actionable P0, P1, or P2 issue remains.
- The source's P1 workflow defect is removed: opening Logs now catalogues the exact stream and immediately loads its newest bounded text. No line, byte, start, end, or numeric range field remains in the ordinary Console.
- Technical hash, timing, retention-depth, and structured-evidence facts remain available under **Stream details** instead of preceding the output.
- The first corrected narrow layout left half of the action row unused while **Show likely failure** occupied the other half. That P2 imbalance was fixed: the lone action now fills the row and shares it only when **Jump/Refresh latest** is actually present.

## Required fidelity surfaces

- Fonts and typography: the existing system UI stack, weights, and hierarchy are preserved; stream output uses the established monospaced log style with readable line height. Labels wrap or reflow without truncation at the checked widths.
- Spacing and layout rhythm: the desktop dialog uses the available viewport for the reader, while mobile keeps compact controls above a large output region. The modal remains contained at 390, 719, 720, 721, and 1095 px with no clipped action or document overflow.
- Colors and visual tokens: navy/slate surfaces, cool dividers, focus blue, muted metadata, and high-contrast output reuse the existing Console tokens. The final formal pass found no contrast, theme, overlap, clipping, or scroll-topology warning.
- Image quality and asset fidelity: this surface contains no raster, illustration, logo, or new icon asset. No placeholder, handcrafted SVG, CSS drawing, gradient, emoji, or text-glyph substitute was introduced.
- Copy and content: stream labels now describe **Error output** and **Standard output** rather than repeating internal phase names. **Load earlier output**, **Jump/Refresh latest**, **Search**, and **Show likely failure** state the user's action directly. Real metadata and log text remain API-backed.
- States and interactions: automatic newest output, progressive prepend with preserved position, return to latest, literal search pagination, likely-failure context, stream switching, active refresh, empty state, expired-read retry, dialog close/focus return, and narrow reflow were exercised through the rendered interface.

## Browser evidence

- Complete frozen-candidate Console matrix: 1,641 checks, zero failures in `/tmp/dc2-readable-logs-console-final/report.json`.
- Focused interaction inventory: 299 checks, zero failures in `/tmp/dc2-readable-logs-focused-final/report.json`.
- Final formal run `formal-web-ui-mtlvv4t9`: 5/5 exact cells at 390, 719, 720, 721, and 1095 px; zero critical findings, zero warnings, and passing coverage.
- All ten final viewport/full-page images were inspected; five pass decisions and zero gaps were finalized in `/tmp/formal-web-ui-verification-nly2pg/manual-review.json`.
- Browser console and network failures: none in the complete and focused Console passes.

## Comparison history

1. The source audit found a P1 task-flow failure: the dialog led with a dense ten-fact grid, showed no output, duplicated internal stream labels, and required users to choose retrieval mechanics or type numeric coordinates.
2. The first implementation made output automatic, widened the reader, collapsed details, humanized stream names, and replaced coordinate entry with bounded plain-language actions. Focused recovery testing then found and removed an unrelated page-level retry inherited from the shared error component.
3. The first responsive comparison found a P2 half-empty action row at 720 px and below. The lone failure action now spans the row; the final same-state desktop/mobile comparison and fresh formal pass found no remaining P0/P1/P2 issue.

## Implementation checklist

- [x] Show newest readable output immediately on open and stream change.
- [x] Remove numeric line/byte range entry from the Console reading journey.
- [x] Keep bounded older-output, latest, literal-search, and likely-failure controls working end to end.
- [x] Preserve stable coordinates, untrusted-output labelling, access boundaries, and exact API selectors.
- [x] Cover short, long, active, empty, expired, failed, multi-stream, wide, narrow, and breakpoint states.
- [x] Pass the complete Console suite, formal geometry/contrast/performance checks, and finalized manual review.

## Follow-up polish

- No follow-up is required for the requested log-reading correction.

---

## Archived prior design QA

# Visual test evidence review design QA

final result: passed

## Comparison target

- Source visual truth: `/home/DevCoordinator2/console/design-reference/test-evidence-review-option-3.png`, the third displayed Product Design direction selected by the owner.
- Browser-rendered implementation: `/tmp/dc2-visual-evidence-console-release/test-evidence-review-feedback-wide.png`.
- Source pixels: 1487 × 1058. Implementation pixels and CSS viewport: 1440 × 1024 at device scale factor 1. Their aspect ratios differ by less than 0.1%, so the source was judged proportionally at the implementation viewport without crop or frame distortion.
- State: dark Console, failed UI test run, selected invalid-password journey step, desktop viewport capture, one open feedback thread, and visible pin/rectangle/arrow annotations.
- Full-view comparison: both artifacts were opened together at original resolution. The final implementation preserves the selected three-zone hierarchy, dominant screenshot, ordered journey rail, compact run context, complete tool strip, capture/finding inspector, annotation discussion, and viewport comparison.
- Focused comparison: the original-resolution full views keep the toolbar, journey rows, capture facts, annotations, comment actions, and official icons legible; separate crops were not needed.

## Findings

- No actionable P0, P1, or P2 difference remains.
- The generated concept includes an **Export evidence bundle** control. It is intentionally absent because the owner requested viewing and commenting, not export; adding an inert or unrequested export path would be false product behaviour.
- The source shows thirteen synthetic steps and three separate comments. The implementation renders the real manifest count and uses one end-to-end fixture thread with three marks; production content grows from factual test evidence rather than invented rows.
- The implementation uses the existing Console's text status badges instead of generated checkmark glyphs and keeps the established global header. This is deliberate product-system fidelity, not visual drift.

## Required fidelity surfaces

- Fonts and typography: the existing system font stack, weights, compact labels, monospaced run identity, truncation, and wrapping match the Console. Formal checks found no measurable text-contrast failure after the first correction.
- Spacing and layout rhythm: desktop matches the selected left/canvas/right proportions. Run facts were compressed into the header so the screenshot begins near the source position. At 1180 px and below, the three-column board becomes a horizontal journey picker plus a non-overlapping feedback tray; exact 1179/1180/1181 and 559/560/561 samples pass.
- Colors and tokens: navy/slate surfaces, cool dividers, blue selection, green pass, amber review, red failure, and annotation colours reuse the product tokens. There are no gradients or decorative effects absent from the Console.
- Image quality and asset fidelity: evidence PNGs retain their native aspect ratio and become zoomable rather than cropped. All interface icons are official Tabler assets under the repository's existing license; no inline or handcrafted substitute is used.
- Copy and content: every visible run, route, state, viewport, time, finding, and comment comes from the API or user input. Missing, invalid, expired, tampered, and unauthorized evidence use honest states.
- States and interactions: select/move/resize/delete, pin, rectangle, arrow, freehand, highlight, text, colour, undo/redo, zoom, fit, Space-pan, clear, step/capture/viewport switching, finding focus, task creation, replies, edits, Plan continuation, resolve/reopen, deletion, and the mobile feedback sheet are all exercised through the rendered UI.

## Browser evidence

- Complete current-source Console matrix: 1,625 checks, zero failures in `/tmp/dc2-visual-evidence-console-release/report.json`.
- Final focused interaction inventory: 283 checks, zero failures in `/tmp/dc2-visual-evidence-design-final/report.json`.
- Final formal run `formal-web-ui-mtkn9iwc`: 8/8 exact cells at 390, 559/560/561, 1179/1180/1181, and 1440 px; zero critical findings and passing coverage.
- All sixteen final viewport/full-page images were inspected; eight pass decisions were finalized with zero gaps in `/tmp/formal-web-ui-verification-jdsp9G/manual-review.json`.
- Browser console and network failures: none in the complete and focused Console passes.

## Comparison history

1. The first formal capture exposed measurable low-contrast metadata, nested scrolling, collapsed-sheet occlusion, toolbar clipping, and document overflow. The palette, mobile scroll ownership, toolbar sizing, and tray layout were corrected before review.
2. The first visually clean breakpoint set still made the three-column canvas too narrow at 901 px. The full desktop board now begins above 1180 px; 1180 and below use the readable tablet/mobile composition.
3. The first source comparison showed a separate four-item run-facts row pushing the screenshot below the source hierarchy. Tier, readiness, and recency moved into the compact run line. The final same-state comparison found no remaining P0/P1/P2 mismatch.

## Implementation checklist

- [x] Match the owner-selected review-board hierarchy and existing Console design system.
- [x] Keep factual screenshots dominant and immutable.
- [x] Make every visible review and annotation control work end to end.
- [x] Turn top-level screenshot suggestions into ordinary Plan feedback.
- [x] Preserve desktop, tablet, mobile, empty, error, permission, tamper, and retention behaviour.
- [x] Pass formal geometry/contrast/performance checks and finalized manual image review.

## Follow-up polish

- No follow-up is required for the requested page.

---

## Archived prior design QA

# Repository deployments dashboard design QA

final result: passed

## Comparison target

- Source visual truth: `/home/DevCoordinator2/console/design-reference/deployments-repository-dashboard.png`
- Normalized source comparison: `/tmp/dc2-deployments-target-1440x1024.png`
- Browser-rendered implementation: `/tmp/dc2-deploy-dashboard-formal-final/screenshots/cell-0004-repository-deployments-dashboard-desktop-viewport.png`
- Focused legacy-repository comparison: `/tmp/dc2-deployments-target-legacy-focus.png` and `/tmp/dc2-deployments-implementation-legacy-focus.png`
- Focused managed-repository comparison: `/tmp/dc2-deployments-target-repo-focus.png` and `/tmp/dc2-deployments-implementation-repo-focus.png`
- Source pixels: 1487 × 1058, proportionally normalized to 1440 × 1024 for comparison.
- Implementation pixels and CSS viewport: 1440 × 1024 at device scale factor 1.
- State: populated dark Console fixture with one healthy observed repository and one managed repository containing a running deployment and a degraded long-content deployment.

## Browser evidence

- The complete Console matrix passed 1,493 checks with zero failures in `/tmp/dc2-deploy-dashboard-final-browser2/report.json`.
- The focused repository-dashboard inventory passed 229/229 checks across 320, 390, 430, 619/620/621, 834, 959/960/961, 1179/1180/1181, 1239/1240/1241, and 1440 px in `/tmp/dc2-deploy-dashboard-interactions-final/report.json`.
- Primary interactions tested: every repository-specific Plan, Progress, Codex Usage, and Decisions continuation; repository-labelled Tests and Health continuations; domain editing; managed and observed lifecycle actions; apply-state disabling; and exact post-action API reads.
- Attribution fixtures deliberately give the two repositories different plan, progress, usage, test, health, and decision states. Assertions prove that no deployment or summary value appears in the other repository section.
- Empty, loading, error, permission-limited, applying, observed, degraded, long-content, missing-data, and partial-usage states remain covered by the complete matrix.
- Browser console errors in the final comparison: none.
- Formal run `formal-web-ui-mtit1v0d` checked 16 exact cells covering desktop, tablet, two mobile sizes, and ±1/at samples around 620, 960, 1180, and 1240 px. It reported zero critical findings and passed coverage.
- All 16 initial-viewport/full-page pairs were manually reviewed and finalized with zero gaps in `/tmp/dc2-deploy-dashboard-formal-final/manual-review.json`.
- Three formal warnings occurred when a below-fold domain-edit control landed exactly on the 960 px viewport edge. The reviewed full-page evidence shows each control fully visible and reachable through normal document scrolling; no element covers it.

## Findings

- No actionable P0, P1, or P2 difference remains.
- The generated target used an ambiguous copy-like glyph beside domains. The implementation deliberately uses the existing small text button labelled `edit`, because the real action changes the routed domain and must not imply copying. This is a truthful interaction refinement, not design drift.
- The implementation adds a small `3 of 4 environments included` line beneath partial Codex usage. The generated target omitted completeness, but the established Console contract requires missing usage to remain visible and never look complete. The note stays visually subordinate.
- Optional P3: the implementation keeps the existing Console shell's slightly denser typography and filled small-button treatment instead of enlarging the global shell to match ImageGen. This preserves the approved cross-page navigation system and does not weaken the selected page hierarchy.

## Required fidelity surfaces

- Fonts and typography: both views use the Console system UI stack with the same strong repository headings, compact labels, readable values, blue continuations, and monospaced repository/deployment identities. Long names and domains wrap without truncation or collision.
- Spacing and layout rhythm: desktop preserves two full-width repository sections, six aligned summary columns, status rails, and five operational deployment zones. The summary switches to 3-by-2 before the shell becomes compact; deployment facts switch at 1180 and 960 px; mobile uses labelled stacked rows. No document-level horizontal scrolling, clipped value, or off-canvas control remains.
- Colors and visual tokens: the implementation preserves the source and product's navy/slate surfaces, cool dividers, blue links, green running/healthy treatment, amber degraded/attention treatment, red unhealthy treatment, and muted evidence metadata. Formal contrast and declared-dark-theme checks produced no critical finding.
- Image quality and asset fidelity: the target contains no raster content or decorative illustration. The implementation uses the existing Tabler arrow asset for continuation links and adds no placeholder, handcrafted SVG, CSS illustration, gradient, or fake icon.
- Copy and content: every visible number and state maps to the fixture/API contract. Missing plan, progress, usage, tests, and decisions remain explicit; partial usage names its incompleteness; no global summary mixes repositories; the removed declared-only side area does not return.
- States and interactions: all enabled controls call existing real commands and re-read state. Viewer/operator/administrator differences, observed-only behavior, applying-state disabling, failure recovery, and repository-scoped navigation remain honest.

## Comparison history

1. The first implementation comparison found a P2 density mismatch against the approved desktop mock: headings, summary values, and deployment rows were too compact. Typography, vertical rhythm, and record spacing were increased while retaining the established Console shell.
2. The first formal pass found a P1 tablet clipping defect: the four-column deployment grid extended 70 px beyond an 834 px repository section. The two-column tablet transition moved to 960 px, and exact 959/960/961 samples now prove all fields and controls remain contained.
3. Focused visual review found a P2 summary-density issue just above 1180 px: six repository summary columns forced long repository-labelled links into cramped wraps. The summary transition now aligns with the 1240 px navigation boundary, while the independent deployment grid keeps its 1180 px boundary. Exact 1179/1180/1181 and 1239/1240/1241 samples pass.
4. The final full-view and focused source-to-render comparisons found no remaining actionable mismatch. The complete Console matrix, formal geometry/contrast pass, and immutable manual-review manifest all pass on the final source.

## Implementation checklist

- [x] Match the selected repository-centred desktop hierarchy and Console visual system.
- [x] Keep each repository's plan, progress, usage, tests, health, decision, and deployments strictly attributed.
- [x] Continue to the exact repository-specific destinations where those routes exist.
- [x] Preserve every real lifecycle and domain action without inventing dashboard mutations.
- [x] Show missing, partial, restricted, and failed evidence truthfully.
- [x] Pass desktop, tablet, several mobile sizes, every responsive boundary, full Console regression, formal verification, manual visual review, and source-to-render design QA.

## Follow-up polish

- No follow-up is required for the requested dashboard.

---

# Design QA: Combined Sketch Review and Annotation Workspace — 2026-09-23

final result: passed

## Audit scope

This audit covers the selected Option 3 visual direction, “Annotation-first comparison tray,” and the implemented Sketch set review route:

- Source target: [approved Option 3](design-qa/sketch-annotation/approved-option-3.png)
- Implementation capture: [rendered Option 3 state](design-qa/sketch-annotation/implementation-option-3-1263x1246.png)
- Paired comparison: [source and implementation side by side](design-qa/sketch-annotation/comparison-option-3.png)
- Viewport: 1263 × 1246 CSS pixels, device scale factor 1
- Route/state: Sketches → set review → Option 3 active
- Theme: existing Console light shell with dark retained review content
- Source decision: `DC2-SKETCH-ANNOTATION-WORKSPACE-SELECTED-20260923`

The source target was opened and inspected before comparing it with the rendered implementation. The implementation was captured from the Console code through a local edge and daemon fixture that served retained sketch images and exercised the same annotation and decision APIs.

## User goal and accessibility target

The owner needs to compare all three generated directions, mark the active image, write comments that attach to the active or selected options, and change each option’s Keep/Reject/Undecided decision without losing the set context.

The audit target is a keyboard-operable, readable review flow with visible focus, clear per-image state, usable mobile reflow, and no hidden or inert core controls.

## Strengths

- The active image remains central while the bottom tray keeps all three options available.
- The selected option, retained annotations, and per-image decision are visible together.
- The annotation toolbar uses the existing evidence tools and preserves the project’s established visual language.
- Comments and decisions stay in the same review route; switching options does not leave the set.
- The mobile layout keeps the three-option tray and exposes a bottom capture-details control.
- The source and implementation share the same hierarchy: set context, active review canvas, comments/inspection, and all-option comparison.

## UX and accessibility audit

The combined Product Design audit found no actionable P0, P1, or P2 findings in the reviewed states.

- Task entry: the existing “Review set” action opens the combined workspace directly.
- Hierarchy: the active sketch is the largest surface; the option tray is secondary but persistent.
- Interaction continuation: opening a set focuses the annotation canvas; switching an option updates the active title, image, annotations, and decision controls.
- Persistence: saved marks and comments return through the retained annotation API; decisions use revision-checked writes.
- Keyboard behavior: the canvas is focusable, the inspector has a responsive toggle, and the existing decision controls remain keyboard targets.
- Responsive behavior: the formal verifier checked 624 × 928 and 1280 × 900 required cells.
- Contrast and geometry: the formal verifier found 0 critical findings across all 4 cells. It retained only 3 non-blocking media/theme warnings for the image-heavy review surface.

## Interaction evidence

The fresh end-to-end browser journey passed at 624 × 928 and 1280 × 900:

1. Loaded all three retained images in the Sketches collection.
2. Opened the combined set annotation workspace.
3. Confirmed the annotation toolbar, active canvas, inspector, three option tiles, and three decision controls.
4. Drew a rectangle mark and posted a comment through the rendered form.
5. Switched to another option while preserving the set route.
6. Changed the active option decision and observed the revision-backed result.
7. Completed the journey with no browser or page errors.

The focused Rust sketch lifecycle test also passed. The current retry used the designated bulk target directory after the first attempt ran out of `/tmp` space during linking.

## Comparison notes

The implementation retains the established Console repository shell around the selected mockup direction. That shell is an intentional project-context requirement; the selected visual direction is applied to the set review workspace inside it. The source mockup uses illustrative sample images, while the implementation renders the retained sketch bytes supplied by the Coordinator.

No P0, P1, or P2 visual or interaction difference remains.

## Evidence and limits

- Formal Web UI run: `formal-web-ui-muer939z-f8d6fcca`
- Formal result: 4/4 required cells passed, 0 critical findings
- Manual screenshot review: `/tmp/dc2-sketch-annotation-manual-review-latest.json`
- Browser journey fixture: `/tmp/dc2-sketch-annotation-e2e.mjs`
- The audit used a local Coordinator edge/daemon fixture for safe real API and persistence behavior. The public authenticated Console tab was not mutated during verification.
- Full WCAG conformance is outside a screenshot audit; keyboard and geometry checks were exercised, while assistive-technology output requires a dedicated screen-reader pass.

## Final checklist

- [x] Approved source target opened and inspected
- [x] Matched implementation screenshot captured
- [x] Side-by-side comparison captured
- [x] UX and accessibility review completed
- [x] Mobile and desktop states checked
- [x] Rendered annotation, comment, and decision journey passed
- [x] No actionable P0/P1/P2 findings remain
- [x] Final result: passed


## API-equivalent Repository Cost Pulse audit (2026-09-27)

### Repository Usage Cost Pulse audit

Date: 2026-09-27 UTC

Source visual truth: built-in Image Gen asset `exec-278394c5-83d4-47be-89f1-d4b500b94cb4.png` (the user-selected displayed option 3, `c76ec26b299747fb96512b5b25e7b234767901634b4802d95373db1ec4f966ee`). The retained source is outside this checkout; the Coordinator decision keeps its identity and hash.

Implementation captures:

- `/var/tmp/dc2-api-equivalent-cost/hold-run-4/wide.png` — 1487×2056 pixels, CSS viewport 1487×1058, dark Console surface.
- `/var/tmp/dc2-api-equivalent-cost/hold-run-4/narrow-2.png` — 390px CSS viewport, light theme, with monetary columns retained in compact tables.
- `/var/tmp/dc2-api-equivalent-cost/design-qa-20260927/source-vs-final.png` — combined source and final rendered comparison input inspected during review.

The fixture route was `#/usage/r0123456789abcdef` with populated repository data, the authenticated owner state, the same repository Usage journey, and the API-equivalent cost, model, activity, outcome, and coverage content enabled. The source and implementation were inspected at the same wide viewport and matched for the dark comparison; the narrow capture checked responsive reflow separately.

## Steps

1. **Open repository Usage.** The repository identity and Usage destination are the first substantial content. The route loads its real usage response and preserves the existing repository navigation. **Healthy.**
2. **Read the cost summary.** The top band keeps provider-reported tokens primary and places the API-equivalent estimate beside model requests and cache efficiency. The value is explicitly labelled as an estimate. **Healthy.**
3. **Compare work phase and model cost.** The phase trend remains visible, and the model panel adds a cost mix, exact token/request counts, average cost per request, and coverage states. **Healthy.**
4. **Inspect outcome and activity attribution.** Outcome cost pulse ranks attributed work; activity rows show tokens, estimate, and share; unavailable rows remain visibly unavailable. **Healthy.**
5. **Inspect timing, tool outcomes, and completeness.** Existing timing/tool sections remain below the cost surfaces, and the completeness disclosure retains subset and rate-card explanations. **Healthy.**
6. **Check narrow layout and theme.** The 390px capture keeps the repository header, metrics, model donut, outcome table, activity breakdown, timing, tools, and completeness readable without page-wide overflow. **Healthy.**

## Findings

No actionable P0, P1, or P2 findings remain. The model mix now sits beside the phase trend at the wide target width, and narrow tables retain the monetary estimate column while collapsing secondary token/coverage columns.

P3: The existing product header and repository identity remain more compact than the generated target. This intentionally preserves established Console navigation and does not affect the selected Cost Pulse hierarchy.

## Interaction evidence

`CONSOLE_VERIFY_WORKSPACE_ONLY=1` completed 389 rendered checks with zero failures. The run exercised the Usage route at wide and narrow viewports, light and dark themes, range controls, repository navigation, coverage disclosure, cost panels, loading/unavailable states, and the existing refresh/error journeys. Fresh final captures also verified the wide two-panel trend/model composition, compact model/outcome tables, and no document overflow at 390px. JavaScript syntax checks passed for `console/app.js` and `console/verify.mjs`.

## Comparison history

The first implementation comparison identified the missing model cost surface and a wide-layout mismatch relative to the selected option. The backend model-cost projection, donut/legend, exact model table, request-average values, side-by-side wide layout, and compact responsive columns were added. Fresh wide and narrow captures were taken under the same route and populated state; the revised comparison is the evidence above.

## Evidence limits

The source visual is a design target rather than a live billing statement. The audit verifies rendered hierarchy, copy, responsive behavior, and interaction evidence; it does not prove provider billing or subscription spend. The live production Console was not changed from this worktree because DevCoordinator2's non-self-hosting boundary requires its own reviewed candidate workflow.

final result: passed

## Performance Cost Matrix 2026-09-28

### Source and comparison

- Source visual truth: retained image `exec-93dc9ba2-00c7-4b7a-92d8-bf92f2b54448.png`, Coordinator sketch `s038ac45e937b98bb`, selected displayed option 3, SHA-256 `d763e761390f658e7d0ea85b55e01130e4830e423bd2782f34a4a3000af57827`.
- Implementation route: `https://console.vr.ae/#/performance/r2c68ddac83a3140a`, hdlripper, authenticated owner state, 7-day window, partial coverage from one of two configured collectors.
- Wide implementation capture: `/home/DevCoordinator2/target/native-console-performance-1790601871362-6e37ff/performance-wide.png` (1440px CSS viewport, full-page 1440×3719 capture, device scale 1).
- Narrow implementation capture: `/home/DevCoordinator2/target/native-console-performance-1790601871362-6e37ff/performance-narrow.png` (390px CSS viewport, full-page 390×4705 capture, device scale 1).
- Combined comparison input: `/tmp/performance-design-qa-comparison-final.png` (source and final implementation crop side by side at 1487×1058 content scale; source 1487×1058, implementation top viewport normalized from 1440×1058).

The comparison was opened and inspected after capture. The selected matrix hierarchy is present in the live route: summary totals, API-equivalent estimate, activity cost table, outcome attribution, review history, partial coverage, and token detail popovers. The existing Performance destination and repository shell remain in place so the required outcome and review journeys keep their established navigation and labels; the selected direction is applied to the cost-matrix content inside that shell.

### Steps and findings

1. **Open repository Performance.** The hdlripper identity and Performance destination render in the first viewport. **Healthy.**
2. **Paint the page from the indexed snapshot.** The first `performance.overview` response returned in under 1 second and honestly showed a refreshing snapshot while the source read continued. **Healthy.**
3. **Complete the monetary refresh.** The background request returned 5,932,881,895 measured tokens and `$12,211.834247` API-equivalent USD in about 1.2 seconds, with Standard rate-card references and `partial` collector coverage. **Healthy.**
4. **Inspect the selected Review Cost Matrix.** Activity rows show provider tokens, API-equivalent USD, request counts, and coverage. Outcome rows retain token totals and per-outcome API-equivalent values. **Healthy.**
5. **Open a total-token detail popover.** The rendered popover exposes input, cached input, uncached input, cache write, output, reasoning output, and their USD components. **Healthy.**
6. **Check the narrow layout.** At 390px the matrix, popover, outcomes, and review history remain readable without horizontal document overflow. **Healthy.**

No actionable P0, P1, or P2 finding remains in the captured states. The source mockup uses illustrative model/file coverage values, while the implementation displays the repository's measured operations and truthful partial-coverage state. That content difference is an intentional data-state deviation, not a visual defect. The existing Performance title, review history, and outcome table remain intentional product constraints so the repository's established journey and attribution controls are preserved.

### Interaction and evidence

- Browser-rendered journey: Playwright against the live HTTPS Console; zero page errors.
- Checks passed: live commit identity, sub-second initial response, cost-enriched refresh, matrix visibility, USD value, all six token breakdown labels, wide screenshot, narrow screenshot, and zero narrow overflow.
- Live daemon source commit: `a5ab799fd1fd73e7d98a092f3ef2489515f83202`.
- Qualified delivery receipt: `delivery-63b896285d26903cdfb0428fc2104809245433ee5a23809eaaed2573d26acc08` from release `v7dafc4aafe8c3acb`.
- API-equivalent basis is an estimate using the administrator-managed Standard API rate-card catalog. It is not a subscription bill or provider invoice.
- Screenshot evidence does not establish full WCAG conformance; keyboard activation of the popover and rendered responsive geometry were checked, while assistive-technology output remains outside this pass.

### Fidelity surfaces

- **Typography:** existing Console typography and hierarchy are preserved; source and implementation use the same readable dark Console family and compact data labels.
- **Spacing and layout:** summary band, matrix table, outcome table, and review history preserve the route's established spacing; narrow reflow has no overflow.
- **Colors and tokens:** selected teal Performance state, semantic partial/complete badges, and API-equivalent USD emphasis are retained from Console tokens.
- **Assets:** the route uses the existing Console shell and no new image asset is required by the selected matrix direction.
- **Copy/content:** API-equivalent, Standard basis, partial coverage, and token component labels are explicit and truthful.

### Final checklist

- [x] Approved source target opened and inspected
- [x] Combined source/rendered comparison input created and inspected
- [x] Wide and narrow rendered captures saved and inspected
- [x] Cost refresh and token popover interactions exercised
- [x] No actionable P0/P1/P2 findings remain
- [x] Final result: passed

final result: passed

## Public upstream feature requests — 2026-09-30

Source: selected first option, Coordinator sketch `sd59f6dba5a44ad09`, and the
user-directed per-comment attachment refinement `s82efb78984dd8871` in batch
`kdddec2283058ce53`. The refined source SHA-256 is
`573148334d7d7a7474725c223076aba31b1d6e29df1a1d25236bcab8e99ff7f6`.
User decisions: `DC2-UPSTREAM-REQUEST-INBOX-SELECTED-20260929` and
`DC2-PUBLIC-FEATURE-REQUESTS-20260929`.

The selected inbox keeps the request collection beside the discussion. Both the
initial request and each comment retain their own files. Public readers can view
content while the originating server and upstream administrators use the same
thread for edits, replies, closure and reopening. Source mockups use illustrative
content; acceptance uses actual persisted tickets in isolated servers. Shared-Console
acceptance will use an explicit temporary ticket after installation. Existing Console tokens and
Inter remain authoritative, including the readable light variant.

### Reviewed journeys and evidence

1. Configure the upstream and retain existing ticket ownership: real Console
   save/reload and previous-upstream access pass.
2. Create, cancel and resume a draft, edit and remove the exact request: real
   persistence and downstream readback pass. A discovered immediate-edit/upload
   race was fixed by completing refreshed readback before closing the editor.
3. Reply with multiple files from both sides: attachment/message identity,
   retry without duplication, failure draft preservation, restart persistence,
   and paging through more than twenty replies pass.
4. Preview images, text and DOCX, and render multi-page PDFs: the native PDF
   iframe was replaced with local PDF.js rendering without document actions.
   Previous/next page, accessible document text and original download work.
5. Public read-only access and MCP parity: unrelated origins cannot mutate a
   ticket, public callers cannot select control-plane operations, and actual
   MCP clients on both servers create, discuss, attach files and close tickets.
6. Wide, phone and transition widths: tested at 1487, 741, 740 and 390 CSS pixels
   in light and dark themes. Primary content, controls and forms remain usable.

Isolated acceptance: `console/verify-tickets.mjs`, 13 passing journeys; evidence
`/tmp/dc2-ticket-journey-final/report.json`. Formal run
`formal-web-ui-mundh7yw-ff3b576c` checked eight discussion, creation and PDF cells,
with zero critical findings. The two media-surface warnings describe the white
PDF canvas and were resolved by screenshot review. Manual review receipt:
`/tmp/upstream-formal-pdf/manual-review.json`, eight pass decisions and zero gaps.
The exact selected source and rendered implementation were combined in
`/tmp/upstream-final-design-comparison.png` and inspected together.

Typography, copy, layout rhythm, token colors, hierarchy, responsive reflow,
attachment grouping, focus, cancellation and error recovery were reviewed. The
real attachment thumbnails were inspected after their bytes finished loading;
redacted Formal UI input captures do not imply missing control labels. The
source does not specify a phone layout, error state or full document viewer;
those states were checked against the agreed journey rather than a fabricated
source image. Full assistive-technology conformance remains outside this review.

Shared Console comparison and final result are recorded below after native
installation; the isolated result alone is not a shared-surface handoff.

### Shared surface and final status

The user authorized merge and installation on 2026-09-30. PR16 was merged and
installed through the reviewed native workflow. Shared acceptance then found a
phone action-menu label defect: the toolbar label-collapse selector also hid
text-only menu items. The direct-child selector repair is committed as
`c46ddc9`, installed, and verified by fourteen two-server journeys, including
phone/tablet close and reopen in both themes. This repair restores the selected
behavior and introduces no new design direction.

The shared Console comparison at `https://console.vr.ae/#/requests` uses the
actual installed implementation, a temporary public acceptance ticket, 1487px
and 390px viewports, dark theme, authenticated local administrator, and public
reader states. The mockup has illustrative ticket content; the rendered capture
has real persisted acceptance content and an additional initial-request file
strip required by the original request. Both images were combined in
`/tmp/upstream-shared-audit/source-render-comparison.png` and inspected.
The paired layout preserves the selected inbox/discussion hierarchy, local Inter
and semantic palette, readable text and compact controls. The phone layout
preserves the thread with a working return-to-list action. Real image thumbnails
and document links remain attached to their originating comment.

Shared acceptance passed eight checks: upstream ownership, both sides' persisted
replies, comment document viewing, narrow layout, closure, reload persistence,
public read-only behavior, and removal of the exact temporary ticket. The public
page and API returned HTTP200 through both `vr.ae` and `console.vr.ae`.
The installed MCP server reports the default upstream `https://vr.ae`.
The native evidence pass checked 1,150 observations, including every served
Console asset against the installed source. The running daemon source is
`c46ddc9c2e8decb89e686b89419ba715776e0874`.

Evidence: `/tmp/upstream-shared-audit/report.json`, paired capture above,
`shared-wide.png`, `shared-narrow.png`, `shared-public.png`,
`/tmp/dc2-ticket-phone-repair/report.json`, and native run
`native-tickets-1790766784122`. A final qualified delivery artifact retains these
reports and captures; its receipt is recorded in the authoritative release.
Earlier failed runs remain failure evidence and do not supply completion claims.

No actionable P0-P2 visual, responsive or interaction finding remains. The PDF
media-surface warnings are intentional document content, reviewed visually.
P3: real server-name avatars use the existing user icon instead of generated
initials. English-source fallback for ticket-specific copy is explicitly
recorded in the feature catalog; it is not claimed as translated coverage.

**Final result: passed.** Shared-source comparison and rendered interactions
are complete; the temporary acceptance ticket was removed after verification.
# Mockup history and continuation-set surface

final result: passed

## Selected source and implementation identity

- The user selected revised option 1 (“First option looks great!”). The source
  is the immutable Coordinator image bound to
  `DC2-SKETCH-HISTORY-SURFACE-REVISED-OPTION1-20261002`.
- Source image: `/var/tmp/dc2-mockup-history-sources/revised-1.png`;
  SHA-256 `383a9bd5d8881c3c841ff9512a4650afd7648eb605470de416a381765286a226`;
  1487 × 1058 pixels; one dark-theme desktop Console surface at the declared
  1440 × 1024 viewport.
- The implementation was captured from the rendered Sketches route in the
  fresh formal candidate. Representative evidence is
  `/tmp/dc2-sketch-integrated/formal-dark/screenshots/cell-0012-story-dark-wide-viewport.png`
  (1487 × 1058 CSS pixels at device scale 1), with matching light, desktop,
  intermediate, and phone captures in the same run.
- The live daemon reports source commit
  `ce6c717b8d545d7cda7f47df103addd92264b131`; the shared Console source and
  static assets were checked against the installed canonical tree. The exact
  Coordinator records resolve to one current node, six graph nodes, and three
  `adjusted_from` edges.

## Comparison and interaction evidence

- Full-view comparison checked the collapsed current-version summary, one
  selected surface scope, the visible batch option strip, current status,
  story context, and the branch-aware history column. The source and render
  use the same layout and state; the fixture's diagram text is intentionally
  different test content, so no invented product content was treated as a
  visual defect.
- Focused comparisons checked the current-version disclosure, multi-option
  continuation cards, rejected/undecided statuses, initial agent context,
  latest comments, annotations, and the history timeline. No additional
  focused crop was needed for typography or controls because those regions are
  legible in the wide and narrow captures.
- The formal browser receipt passed 32 cells in each theme, including gallery,
  bounded search, story, scope, context, comments, editor, and empty-search
  states across phone, intermediate, desktop, and wide sizes. The manual
  receipt passed every corresponding cell. The real API journey passed 36
  checks, including publish validation, duplicate digest and cycle rejection,
  multi-selection persistence, legacy non-promotion, description revisions,
  paging, restart persistence, and stale-write prevention.
- Product Design audit findings: no actionable P0, P1, or P2 differences.
  Typography, spacing/layout rhythm, colors/tokens, image treatment, copy,
  focus, responsive reflow, and current/history semantics were reviewed in
  both themes. The only evidence limit is that screenshots cannot prove full
  assistive-technology conformance; keyboard and rendered interaction checks
  covered the declared journey controls.

## Comparison history

- Earlier evidence was intentionally marked blocked because it covered only
  the general Console and had no Sketches assertions. That record remains
  historical and was not reused as a pass.
- The fresh formal candidate added the complete Sketches matrix, the paired
  manual review, and the real publish → search → story → resolve → reload
  journey. It found no P0–P2 issue, so no visual fix or direction change was
  required after the selected source was confirmed.

## Final checklist

- One immutable image per surface/state/theme/viewport, with agent-authored
  searchable context and parent lineage: passed.
- All options, rejected nodes, multiple continuation selections, mutable
  comments, and legacy records remain inspectable: passed.
- Current implementation source comes only from explicit Coordinator
  resolution, never timestamps or stale Keep flags: passed.
- Formal receipt, manual receipt, Product Design comparison, live source
  identity, and real API persistence evidence are retained: passed.
# Storage Console design QA

Source visual truth: `Coordinator sketch image `s7b4de24cfd2223ad` (retained source image)` (selected Coordinator sketch `s7b4de24cfd2223ad`, 1487 × 1058, dark theme).

Implementation comparison: [/mnt/build-storage/dc2-storage-provider-candidates/product-audit-20261003/implementation-dark-wide-viewport.png](/mnt/build-storage/dc2-storage-provider-candidates/product-audit-20261003/implementation-dark-wide-viewport.png), 1487 × 1058 CSS pixels, device scale factor 1. The paired comparison is [/mnt/build-storage/dc2-storage-provider-candidates/product-audit-20261003/source-vs-implementation-dark-wide.png](/mnt/build-storage/dc2-storage-provider-candidates/product-audit-20261003/source-vs-implementation-dark-wide.png).

## Journey review

1. **Open Storage and scan the inventory** — passed. The collection, filters, Scan action, coverage notice, and measured artifact rows are visible. The live scan operation returned a durable job and the Console kept reads bounded.
2. **Filter and inspect safe data** — passed. Safe-to-delete rows show their concrete reason, size, ownership, last check, and scheduled cleanup. The inspector exposes dependencies and policy details.
3. **Protect and remove protection** — passed. Both actions persisted through the real `storage.protection.set` operation and kept the inspected artifact visible after its safety state changed.
4. **Plan and delete an exact safe target** — passed. A rebuildable `.ruff_cache` was selected, planned, deleted through the shared cleanup engine, and verified through receipt `sjeb9a3d8769eb54921f7c12bd` with 106,496 bytes reclaimed.
5. **Edit policy and review history** — passed. The policy form reads and writes the native 3-day/14-day defaults, and cleanup history reads durable receipts.

## Comparison findings

The implementation preserves the selected direction's hierarchy: a compact collection on the left, a persistent inspector on the right, green safe-to-delete status, locked current resources, concrete reasons, and an explicit permanent-data warning. The runtime uses observed inventory data, so the live comparison shows actual unknown and needs-review volumes rather than the retired GlobalFinance group from the concept image. That content difference is required for truthful behavior and does not change the selected layout or interaction model.

Typography, spacing, colors, icon treatment, responsive reflow, copy hierarchy, and the dark-theme balance were reviewed against the paired 1487 × 1058 captures. No actionable P0, P1, or P2 visual or accessibility finding remains. The formal browser run covered 15 cells across phone, intermediate, breakpoint, desktop, and wide layouts with `formal.result: passed`; the manual screenshot review covers all 15 cells in `/mnt/build-storage/dc2-storage-provider-candidates/console-formal-2a0d7ae/manual-review.json`.

P3 follow-up: the row checkboxes are visually compact. The table keeps their programmatic names and the surrounding row remains usable; increasing their visual hit area can be considered in later polish.

Comparison history: the initial implementation was revised to keep the inspector visible after protection changes, remove narrow-screen table overflow, shorten only the filter-menu labels that could not fit native controls, and stabilize the initial inventory render. The final paired comparison above was captured after those fixes and found no actionable P0-P2 issue.

**final result: passed**

## Agent Settings — Policy Matrix (2026-10-04)

### Source and implementation

- Source visual: Coordinator sketch batch `kd521ccda0a112e60`, selected node `sa69a7f252db8c65d`
- Source identity: SHA-256 `6d4dbfd15b2b23f5bc97686f5300d916a00821150e402f75c63cf518ff586706`
- Implementation capture: `design-qa/agent-settings/implementation-dark-1487x1058.png` (SHA-256 `507e62074443d3721d2a703d6e0bff8bfd01a4fc6877098278108664c5b88993`)
- Comparison conditions: dark theme, populated administrator state, 1487×1058 CSS viewport, one Console surface. The implementation capture was inspected after saving and the source was inspected from the selected immutable sketch.

### Findings

- The implementation preserves the selected matrix hierarchy, dark Console token family, compact scope/harness/capability strip, role table, and bottom save action.
- The current capture uses three fixture roles while the approved source depicts the full 13-role product state. This is a comparison evidence limit; the live candidate’s seeded role registry contains the complete 13-role set and must be captured again in the final handoff.
- No actionable P0/P1/P2 visual issue was found in the captured state. The final comparison remains preliminary because the live Coordinator delivery and source-identity receipts were unavailable.

### Verification limits

- The screenshot proves rendered hierarchy and visual state only; it does not prove assistive-technology behavior, live persistence, authorization, or the complete 13-role populated surface.
- The repository’s Coordinator service timed out while final delivery evidence was being requested.

final result: blocked

## Performance loading progress and token-detail repair — 2026-11-15

The selected current Product Design continuation is the adjusted child `sa883456b1cc80992`, batch `k62a66b8af96ee389`, with parent `s059881c2d3594edd`. The retained source image is the generated-image artifact `exec-7475c8e8-f84e-4cec-8bb8-deb3926edc1a.png`, SHA-256 `c1d649763a8023f28a601bf9361b874a79f8bc36ec5efd2fe2cf2b8c0ca38b59`, actual viewport 1975×796. It shows the selected inline spinner beside Overview usage with a measured remaining-time estimate. The parent and the two rejected first-pass options remain retained historical records.

The implementation shows that inline signal after one second of an owned token read. It uses an indeterminate spinner and an explicit estimate only after three comparable completed source reads; otherwise it says the remaining time is unknown, and an overrun says it is taking longer than estimated. The collector deadline is never presented as an ETA. Token-detail popovers now show provider components when supplied and a clear unavailable message for breakdowns that do not contain those components, instead of a list of empty dashes.

The current rendered journey passed 583 checks across both themes and widths 390, 927, 1239, 1440 and 1001 pixels, including delayed reads, remaining-time estimates, mobile visibility, reloads, review continuation and token-detail popovers. Formal run `formal-web-ui-mwi2izco-2cbb43a4` passed all 32 light/dark cells at widths 390, 1001, 1443 and 2153 pixels. The separate manual receipt passed all 32 cells. Evidence is retained in `/tmp/performance-progress-formal/` (`report12.json`, `manual-review.json`, `review-queue12.json`, screenshots) and `/tmp/performance-progress-browser-final2/`. The formal run has two existing intentional narrow-table scroll warnings and no P0-P2 finding.

This visual review covers the selected adjusted state and the delayed pending state; live source identity and live timing remain deployment checks. The source comparison is limited to the one-window selected mockup and its pending state; no current mockup exists for unrelated Console routes. The current Product Design audit remains pending until the live candidate is deployed and its source identity is verified.

final result: blocked


## Usage selection visibility and completeness chrome repair (2026-10-08)

### Source and implementation

- Approved source direction: Coordinator decision `DC2-USAGE-COST-LEDGER-REDESIGN-20261001` (`n24658c01816d4dd4`), retained Cost Ledger mockup asset `01a0df7a-c47a-78d0-bc42-fa890c1c8c6e/exec-698e1bd7-6703-4ce9-8824-eb2f8c495d9b.png`, SHA-256 `a9569621187fa9ec6715a4225546439d392d8789db3762213aae66a6e977ef24`.
- Implementation source: worktree commit `bfa9f70b2109de959a7bb24fb51e380b4c458ffe`.
- Comparison conditions: dark Console theme, repository Usage route, populated usage fixture, 1487×1058 CSS viewport, authenticated operator state, same source target and route family.
- Implementation captures: `/tmp/dc2-usage-selection-audit/01-base-dark-1487x1058.png` (SHA-256 `98c36431259d1b14f1a5dba0827b3ee23914f9abebf44e20e7a3d55470f1b323`) and `/tmp/dc2-usage-selection-audit/02-model-selected-dark-1487x1058.png` (SHA-256 `d9f25019e3b7d6c5e683fd8baaf3f0a63759a0d48671454191dc421451657a5e`).
- Formal receipt: `formal-web-ui-muzvtubl-669ea5d3`, `formal.result: passed`, candidate `c28a36b5880e41281c0a92662e9981510b80ba7ed43ae3b0c38352387f21f433`, source SHA-256 `1ec21c41725d9dacdaaa95b698b4634c739b773ca0505c56c1d43d4cb033e232`, artifact manifest SHA-256 `30d96352567fc9fc3d9bc501a7a607544d5290236c805eddde398d7c70323363`.
- Manual receipt: `/tmp/formal-web-ui-verification-HZXbsq/manual-review.json`, `manual.result: passed`, all four cells reviewed.

### Journey review

1. **Open repository Usage** — passed. The usage title, range controls, token summary, phase chart, model ledger, activity and timing sections are readable in the initial and full-page captures.
2. **Select a model** — passed. The selected row remains recognizable and the detail panel appears in the same viewport after activation on desktop and mobile.
3. **Read incomplete-data state** — passed. The large repeated completeness sentence and bottom provenance block are removed; a compact state indicator and labelled information hint preserve access to the explanation without displacing the dashboard.
4. **Use the phone layout** — passed. The title occupies its own row, range controls and coverage hint share the following row, and no content overlaps or clips.

### Findings and iterations

- Initial formal candidate was blocked by a loading capture, missing fixture-shape/source bindings, and a zero-width model-name track. Those were corrected before the passing run.
- The first visual pass found the model names unreadable in the narrow ledger column. The row now gives the model name the flexible track and collapses redundant bar/share columns while retaining cost, status and chevron affordances.
- The first phone capture found the range switcher overlapping the Usage title. The repository-scoped header now uses a two-row grid below 760px.
- Typography, spacing, colors/tokens, icon treatment, responsive reflow, copy, and interaction continuation were reviewed in the paired captures. No actionable P0, P1, or P2 issue remains.

### Accepted deviations and limits

- The approved source includes the older visible completeness sentence and a cache-rebuild state. The current user-directed repair intentionally removes the duplicated sentence/provenance panel and retains the honest state through the compact indicator and on-demand hint; the rebuild state was not active in this populated fixture.
- The source and implementation use different measured values and model names because the implementation is bound to the real usage fixture; this is an expected content difference, not a visual-target substitution.
- Screenshots do not prove persistence, authorization, or assistive-technology behavior; those are covered by the rendered interaction suite and remain distinct from this visual comparison.

**final result: passed**


# Usage worktree scope first-version handoff — 2026-10-08

final result: blocked

The selected Usage worktree-scope direction is implemented in the Console and has a focused rendered journey. The current evidence covers the anchored checkbox scope control, consolidated selection, partial selection, empty selection, and canonical `codex` grouping; the formal browser receipt, manual screenshot receipt, Product Design audit, and live source-identity verification remain outstanding for this new surface.

The remaining blocker is delivery of the CodexMulti producer build containing schema 9 worktree attribution. Until that build is installed and exercised through the Coordinator collector, per-worktree totals remain explicitly unavailable while consolidated historical totals remain valid.

## Performance usage recovery — 2026-11-15

The current repair restores pending period and lifetime measurements, keeps outcome attribution on one query path, and prevents the outcome table from wrapping headings into individual characters at intermediate widths. It preserves the existing Console controls and visual language.

The current fixture journey passed 343 checks. Formal run `formal-web-ui-mwh63f6r-2c5c30c9` passed all 24 light/dark cells at 390, 599, 600, 601, 999, 1000, 1001, 1249, 1250, 1251, 1443 and 1920 CSS pixels. Every initial and full-page image was manually reviewed after the formal pass. The initial review found a P2 table-width defect at 1001 pixels; the existing stacked layout now applies through 1250 pixels, and the complete formal/manual rerun passed.

Current implementation evidence is retained in the private fixture bundle `/tmp/formal-web-ui-verification-Ts4QMX/`, including `report.json`, `manual-review.json`, and the numbered initial/full-page screenshots. These images use synthetic measurements and prove layout and interaction only. They do not establish live usage availability or full assistive-technology conformance.

The Product Design catalog was refreshed and the audit/design-QA contracts were loaded. The previously approved Performance Cost Matrix image is retained as a legacy record, with no current Performance continuation selection. It cannot be silently promoted to a current design source. The owner has been asked whether the existing Console layout should be the reference for this repair. Until that reference is confirmed, there is no valid current source/implementation comparison, and no Product Design pass is claimed.

Typography, colors, assets and copy retain the existing Console system. The responsive repair changes only when the existing outcome/review columns stack. The independent live-data acceptance must still verify measured totals, activity and outcomes after the reviewed deployment. The prior historical comparisons above remain preserved; this entry does not replace their source images or reinterpret their decisions.

final result: blocked

## Performance activity retention follow-up — 2026-11-15

Live verification after the usage recovery found measured headlines but missing activity rows and chart groups. The compact review response fallback had removed the known breakdowns from the dedicated Performance response. The follow-up preserves those measurements, fills a missing repository activity aggregate from measured activity rows, and keeps the refreshed overview headline when returning from a review. Repeated activity names now include their recorded phase so users can distinguish the rows.

The rendered journey passed 373 checks, including a 40-row activity table with unavailable costs and refresh/review continuation. Formal run `formal-web-ui-mwhcryr8-ee6f36c8` passed all 24 light/dark viewport cells. Every initial and full-page capture was reviewed, and the separate manual receipt passed all 24 cells. Evidence is retained in `/tmp/formal-web-ui-verification-chzXya/`. A browser probe confirmed that the existing narrow table scroll exposes the rightmost values without document overflow. No P0-P2 visual finding remains in this fixture; the compact overflow-legend wrapping is minor existing polish.

These synthetic measurements establish rendered behavior only. Real repository acceptance remains required after deployment, and the current visual reference question in the preceding recovery entry is still unanswered. No source-comparison or qualified delivery pass is claimed.

final result: blocked

## Performance measurement scope correction — 2026-11-15

Final review found that named-workstream reviews could display repository activity and components beside a smaller scoped total. Chart bucket popovers also reused aggregate component details. The Console now uses scoped outcome cost for review totals, omits the unrelated repository matrix for a named workstream, and leaves unsupported bucket details unavailable. Repository overviews, unscoped review matrices, and each outcome's own cost remain available.

The expanded rendered journey passed 463 checks across both themes and five widths. It reproduced 14 failures before the correction and now covers distinct repository/workstream totals, known and unknown scoped components, both chart bucket types, and outcome continuation. Formal run `formal-web-ui-mwhe921u-c4fe6068` and its separate manual receipt passed all 48 cells: dense overview and selected workstream review in light/dark at the same 12 widths as the preceding runs. Both captures for every cell were reviewed; no P0-P2 finding remains. Private evidence: `/tmp/formal-web-ui-verification-0tHLd5/`. Two initial setup failures are retained separately and are not passing evidence.

This verifies synthetic rendered behavior and the scope correction, not real source availability. The current visual reference remains unconfirmed as documented above, so source comparison and qualified visual delivery remain pending.

final result: blocked

## Performance fresh-load and reload recovery — 2026-11-15

The repeated live report exposed a shared query-completion problem. On the deployed source, an ordinary Performance URL took about 406 seconds to populate, then about 497 seconds again after reload. Reload generated different exact query timestamps, while repeated revalidation could hold back a query with no measurements. Pending responses also displayed unavailable or empty conclusions.

The repair anchors the period and all-recorded cutoff in the URL before requesting data, gives actively waiting cold queries priority over stale revalidation, and keeps pending overview and selected-review measurements visibly loading. Refresh advances relative windows while preserving explicit custom boundaries. The current CodexMulti usage-v2 contract 1 and format 3 interface was verified against the live producer; its DuckDB/Parquet storage is consumed through that interface.

The existing rendered journey now passes 543 checks, including bare-URL reload, pending review completion and explicit refresh. Formal run `formal-web-ui-mwhuoaey-e21dc91e` passed all 32 cells: loaded and pending overview/review states, light/dark themes, and widths 390, 1001, 1443 and 2153 pixels. Every initial and full-page capture was manually inspected after the formal pass, and the separate manual receipt passed all 32 cells. No P0-P2 visual finding remains. Private evidence is retained in `/tmp/formal-web-ui-verification-yeGX0e/`. The preceding configuration-only blocked run remains in `/tmp/formal-web-ui-verification-AKv2eF/` as diagnostic evidence.

These fixture captures verify loading semantics and rendered behavior, not live query latency. The bare-URL/reload acceptance must be repeated after deployment. The visual-reference question documented in the earlier recovery entry remains unresolved; no source-comparison or qualified visual-delivery pass is claimed.

final result: blocked

## Performance token summary loading comparison — 2026-11-16

The current continuation source is the Coordinator-resolved `console-performance-loading` sketch `sa883456b1cc80992`, revision 6, image SHA-256 `c1d649763a8023f28a601bf9361b874a79f8bc36ec5efd2fe2cf2b8c0ca38b59`, a single dark Performance window at 1975×796. The rendered comparison uses the matching formal cell `cell-0172` at the same viewport and dark theme; its viewport and full-page captures are retained under `/mnt/build-storage/codex/console-usage-83-20261116/formal-complete4/screenshots/`.

The source and render keep the same repository shell, Performance heading and range controls, right-aligned summary cards, Overview usage row, inline loading indicator, token breakdown strip, outcome card and review details. The source illustrates a comparable-read estimate of about two minutes; the render correctly shows `Estimated remaining: unknown` because this state has no qualifying comparable reads. Source values and repository names differ because the render uses the populated Performance fixture. These are allowed data-state differences under the selected sketch constraints.

The comparison found no P0, P1 or P2 visual issue. The loading signal remains inline and does not displace the page, the unknown estimate is explicit, and the dark palette, spacing and hierarchy remain coherent. Minor legend wrapping at narrow widths is existing P3 polish and does not block the journey.

Evidence:
- Approved source: `/mnt/build-storage/codex/console-usage-83-20261116/approved-performance-loading.png`.
- Formal receipt: `/mnt/build-storage/codex/console-usage-83-20261116/formal-complete4/formal-receipt.json`, `formal.result: passed`, 180/180 required cells.
- Manual receipt: `/mnt/build-storage/codex/console-usage-83-20261116/formal-complete4/manual-review.json`, `manual.result: passed`, 180/180 cells reviewed.
- Product Design audit: `/mnt/build-storage/codex/console-usage-83-20261116/product-design-audit.json`.

final result: passed

## Performance startup and token popover follow-up — 2026-11-17

The actual `bec25def` browser run found first-visible totals taking 1.1–2.8 seconds and a lifetime token popup extending 66 pixels beyond the mobile viewport. The displayed measurements matched the API. The failed run is retained at `/mnt/build-storage/codex/console-usage-83-20261116/live-console-bec25def-20261117-final-01/`; it does not qualify delivery.

The follow-up starts the exact period and lifetime requests while repository metadata loads, defers hidden language-option flag images until the menu opens, and keeps every shared token popup inside the viewport and outside table clipping. It preserves the selected inline loading status and honest remaining-time behavior from sketch `sa883456b1cc80992`, continuation revision 6, SHA-256 `c1d649763a8023f28a601bf9361b874a79f8bc36ec5efd2fe2cf2b8c0ca38b59`.

Fresh formal run `formal-web-ui-mwkjxlhj-654eff6a` passed all 210 required cells, including lifetime popup states at every declared viewport. Its separate manual receipt covers all 420 saved images with no blocking finding. Both receipts are retained under `/mnt/build-storage/codex/console-usage-83-20261116/formal-prefetch-lifetime-01/`; they cover nine declared UI inputs and are distinct from complete repository source qualification. Focused rendered verification passed 1,023 Performance, 549 workspace and 289 localization checks, including exact-scope prefetch and opening/scrolled popup containment. Existing narrow legend wrapping and the single activity-table horizontal scrollbar remain minor, usable limitations.

The approved image was compared with current dark 1975×796 captures for pending usage, measured headlines awaiting rich data, and lifetime details. The comparison is retained in `/mnt/build-storage/codex/console-usage-83-20261116/product-design-audit-prefetch-lifetime-fixture.json`. Its fixture comparison passed; its final result remains incomplete until shared live comparison and actual browser/data acceptance pass on the installed candidate. The preliminary real-API trace with candidate assets showed 450–560 ms visible totals, but is explicitly not deployed acceptance. Runtime receipts and the Coordinator outcome retain the final delivery status; this source entry does not convert a preliminary check into completion.

# Project Explorer design QA — 2026-11-17

final result: blocked

The integrated fixture supports inspecting linked branches and copies, editing
metadata, and reviewing removal. Formal checks and complete screenshot review
pass in both themes, with real persistence and cleanup exercised by the native
browser journey. The 2026-11-18 evidence remains limited to that fixture. Shared
Console formal/manual verification, Product Design audit, live source-identity
verification, and qualified delivery remain pending; a confirmed host readiness
race also blocks release. Handoff is preliminary and incomplete.

Release correction: the earlier handoff claim remains invalid. The previous
manual decisions were generated for all cells without inspecting every required
screenshot pair, and the Product Design
pass lacked the paired source/rendered comparison and shared live preview.
Those receipts do not establish manual review, design approval or delivery.
Coordinator decision `DC2-PROJECT-EXPLORER-RELEASE-EVIDENCE-CORRECTION-20261117`
records the correction. The replacement fixture evidence below does not
rehabilitate those receipts; unrelated earlier audits above remain untouched.

## Source and implementation

- Source visual truth: `.devcoordinator/project-explorer-design/relationships-fd27a5530c2f.png`, Coordinator-selected option 3 `s3ab8fce40b07f39e`, resolved revision 2, 1487 × 1058 px, dark populated Copies state.
- Source image SHA-256: `fd27a5530c2faba0f78c4f95920b209085fbb6eeb9ca575236a11933f338a552`.
- Integrated fixture candidate: `b536607`; PR 96 remains unmerged. The subsequent backend readiness repair is in progress and is not qualified by these receipts.
- Current formal source digest: `28dec0659f3a88a4e1e3e14cb45d9e4b75135d197b72ac1832b13398a6606815`. This binds declared UI inputs and observed fixture source bindings, not the complete repository or live deployment.
- Retained evidence bundle: `project-explorer-release-20261117.6a7KuD`. Its `browser-integration-formal-repeat` subtree contains the current light/dark reports, review queues, and screenshot pairs. Earlier bundles remain historical. Cold evidence remains private; only bounded identities are recorded here.

## Incumbent design and scope

This is an Operate surface extending the existing Console. `PRODUCT.md` pins
Inter typography, semantic light/dark colors, and bundled Tabler icons.
`console/project-explorer.css` inherits the font and consumes the existing
background, panel, text, border, accent, status, and shadow tokens from
`console/design-system.css`; it introduces no separate palette or typography
system. Shared buttons, fields, focus treatments, and dialogs retain their
Console styling.

The selected composition links the GitHub and local source/build trees, with
branch/copy details below. At desktop widths the trees have bounded scroll
panes; narrower layouts stack them in document flow, and the project rail
becomes a drawer. The mobile Storage correction keeps the caption full width
and places Source/Builds labels beside each amount. These are Explorer-specific
layout rules, not new system-wide conventions. No unrelated design-system
change was made.

Impeccable context reports no root `DESIGN.md`. That is pre-existing
documentation drift; the incumbent CSS and product brief remain the visual
context. This handoff does not create or refresh `DESIGN.md`, a token sidecar,
or global design rules.

## Verified fixture journeys

1. **Inspect project branches and copies.** The native browser journey verifies explicit project membership, actual branch/copy relationships, navigation to Plan, and selection/search preservation during refresh.
2. **Inspect metadata and ancestry.** Stored descriptions and commit disclosure come from the real fixture API and Git history. Storage keeps missing measurements explicit; History records actual metadata changes.
3. **Edit and reload.** Metadata persists after reload, concurrent edits cannot silently overwrite intent, and operator/viewer access is exercised. The phone journey reaches Save and Cancel, verifies the saved value, and preserves cancellation behavior.
4. **Review and execute removal.** Primary copies remain protected; reloading a pending review restores one dialog and one job. The journey actually removes a remotely preserved temporary checkout and requires the displayed explicit administrator approval before removing dirty local data.
5. **Navigate and read across sizes.** Keyboard tree navigation keeps selection accessible, including scrolling within the bounded panes. The native journey checks both themes at 390, 760, 1050, 1440 and 1487 CSS pixels and reports no browser exceptions.
6. **Review every declared visual cell.** Fresh integrated formal and manual receipts pass 92/92 cells per theme. Independent agents opened all 184 initial/full-page pairs: 368 images, with individually authored observations and no carried decisions. Coverage includes Copies, commit disclosure, editing, removal, Branches, Overview, Storage and History, with declared widths from 390 to 1920 pixels and breakpoint-edge samples.

These are fixture verification results, not a completed Product Design audit.
The final manual reviews report no remaining P0-P2 finding within their
reviewed cells. The selected dark mockup does not establish a light-theme
comparison target or references for states it does not depict.

## Iteration history

- Earlier formal candidates retain their diagnostic history: missing authentication/source binding, off-screen commit continuation anchors, and a transient timing sample. Subsequent changes added current/rollback generation rows, queued removal review, and the duplicate-dialog guard. Those automated results cover their exact candidates only.
- The earlier `project-explorer-formal-final2-20261117` manual and Product Design pass claims remain invalidated by the correction above. The old 23-check browser report does not replace the current native journey.
- Actual screenshot review then found a P2 phone Storage defect in both themes: a word-wide caption and amounts without visible Source/Builds labels. `browser-mobile-repro/report.json` reproduced the affected check failing, with 29/30 checks passed.
- Commit `36a6246` repaired the caption and labels, corrected the unmeasured-items wording, and extended the native journey for phone Storage, keyboard scrolling, and phone Save/Cancel. `browser-mobile-fixed/report.json` passes all 30 checks, including the original failing check.
- The complete formal matrix was rerun after that repair. Reviewers opened every new initial/full-page pair; the light and dark iteration-2 notes explicitly resolve the Storage P2 findings. Both finalized manual receipts pass all 92 cells, with zero carried decisions or review gaps.
- The integrated `b536607` fixture was then checked afresh. `browser-integration-formal-repeat` passes 31 native browser checks and the full 92-cell formal matrix in each theme. Separate `manual-light-integration.json` and `manual-dark-integration.json` receipts bind all newly inspected pairs to those exact formal runs; the earlier repaired-candidate receipts are retained as history.

## Evidence

All current references below belong to `project-explorer-release-20261117.6a7KuD`.

| Evidence | Identity | Verified result |
| --- | --- | --- |
| Light formal | `formal-web-ui-mwlhizp6-b18463ae`; `browser-integration-formal-repeat/formal-light/receipt.json` | `formal.result: passed`; fresh complete 92/92; readiness-eligible within the declared UI scope |
| Dark formal | `formal-web-ui-mwlhnbqj-f2005008`; `browser-integration-formal-repeat/formal-dark/receipt.json` | `formal.result: passed`; fresh complete 92/92; readiness-eligible within the declared UI scope |
| Light manual | `manual-light-integration.json`, finalized 2026-11-18 02:29:03 UTC | `manual.result: passed`; 92/92 newly inspected screenshot pairs, bound to the light formal run |
| Dark manual | `manual-dark-integration.json`, finalized 2026-11-18 02:28:52 UTC | `manual.result: passed`; 92/92 newly inspected screenshot pairs, bound to the dark formal run |
| Native browser | `browser-integration-formal-repeat/report.json` | 31/31 checks, including persistence, actual cleanup, explicit data-loss approval, keyboard scrolling, and phone Save/Cancel |

The review queues and manual receipts retain the exact cell, state, theme,
viewport, screenshot hashes, notes, and timestamps. Iteration findings remain
in `manual-light-a-iteration2.review-notes.json`,
`manual-light-b-iteration2.notes.json`, and `manual-dark-iteration2.notes.json`,
alongside the earlier failed-review artifacts. Current observations are in
`manual-light-integration.notes.json` and `manual-dark-integration.notes.json`.

Supporting integrated checks passed: Performance 1,487/1,487
(`performance-integration/report.json`), cache 173/173
(`cache-integration/report.json`), Rust workspace 1,027 passed and 31 ignored
(`workspace-integration-final-receipt.json`), and skills 23/23
(`skills-20261118T021828Z-3857950-d47bb7/check-report.json`). These results do
not establish complete host or release acceptance.

`paired-fidelity-integration.json` records only a preliminary isolated paired
observation of the selected dark mockup and the integrated fixture at
1487 × 1058, with commits expanded. It preserves the comparison and its limits;
it is not the required Product Design audit on the shared Console.

## Evidence limits and remaining handoff

The native journey uses a real backend and disposable Git/filesystem fixtures;
it does not prove the shared live deployment or the live GitHub provider.
Formal captures mask native field values and account details. Some tree rows
and phone editor buttons lie beyond a current scroll viewport; their
reachability and behavior are established by the separate native journey,
not by claiming those controls appear in every screenshot. No full
assistive-technology conformance claim is made.

Host acceptance remains incomplete: the full run passed 61/63 and the targeted
rerun passed 2/2 (`root-integration-report.json`,
`root-integration-targeted-report.json`, and
`root-integration-composite-receipt.json`). This is not one complete 63-case
pass. The original failure exposed a confirmed race where a restarted process
could reuse old healthy status before its HTTP listener accepted connections;
the targeted success does not invalidate that finding. Backend repair and a
deterministic regression are underway under outcome `p4e4cea8df44ff405` and
decision `n831aa867ed48fb6e`
(`DC2-RECOVERY-HTTP-READINESS-FRESHNESS-20261118`).

The integration owner must finish that repair and required release checks before
merge and activation. The shared Console then needs its own formal pass,
complete manual review, and Product Design audit against the current selected
sketch with paired source/rendered evidence under matching conditions. Those
gates must pass before live deployment/source-identity verification and the
qualified delivery receipt can complete handoff. The existing Coordinator outcomes
`pa247566084de30d6` and `p3f7e41c32deab9a5` remain authoritative for that work;
this report records evidence, not completion or design approval.

## Performance compact command and summary band — 2026-11-18

The selected continuation is sketch s5f8db40349080d73, revision 9, surface console-performance-loading, with source image SHA-256 6036cb9537165f7244fb10688a8f1d2478832682259077790fe3ca524bdc8dc2. The source is one dark settled Performance window at 1523×1033: controls and four summary metrics share an approximately 80px band, followed immediately by the date/status line, distribution panels, and activity table.

The initial comparison caught a missing mobile calendar asset: the Custom dates control rendered as a filled square. The implementation now supplies the Tabler asset and CSS mask, and the existing browser journey checks that both compact action icons decode successfully. The complete corrected browser rerun passed 1,487 checks; an earlier interrupted run remains incomplete and is retained separately.

The preliminary manual and audit passes recorded in PR99 were invalid. Passing decisions had been generated before every current screenshot was inspected, and the audit cited captures from before the calendar correction. Those artifacts are retained under their `invalid-*` names, with the reason and hashes in `formal-run-238-calendar-20261118/evidence-invalidation.json`. They provide no acceptance evidence.

The genuine formal receipt `formal-web-ui-mwldj0m5-6937c167` passed all 238 required cells with no gaps. Maximum fixture navigation LCP was 640 ms and TTFB was 6.1 ms. Its 2,654 warnings comprise 24 contained horizontal scrollbars, 2,570 allowed contextual overlays, and 60 finding-cap notices. The declared source covers 57 UI inputs and is distinct from complete release qualification.

Three independent reviewers subsequently opened and inspected every current viewport and full-page screenshot: 476 images across all 238 cells. Their decisions and image hashes are bound in `formal-run-238-calendar-20261118/actual-review-binding.json`; the finalized `manual-review-actual.json` passed all 238 cells, SHA-256 `114824c38e1ab1aee7cd1e4a3a9cb08a0a3d82ab6027e3c34eb872bc8e69f91e`.

After that valid manual pass, the selected source was compared with newly captured, source-bound desktop and phone journeys:

1. Open repository Performance — fixture comparison passed. The 78.796875px summary band at 1523×1033 puts controls and metrics together, with explicit missing-rate/request labels below.
2. Open period token details — fixture comparison passed. The popup presents the correct period components, visible focus, and unavailable prices without clipping.
3. Open recorded token details on a 390×844 phone — fixture comparison passed. Calendar and refresh glyphs are visible, and the lifetime popup remains inside the viewport.

Current captures, their manifest, and the Product Design comparison are in `/mnt/build-storage/codex/console-performance-kaizen-20261117.T25KDg/selected-audit-corrected-20261118/`. The audit SHA-256 is `e11d9c6dfdfdb809f35b823d60be346dd1b5889209829f57808ccaad82bc1475`. No P0–P2 fixture finding remains; existing activity-legend wrapping is retained as P3 polish. Synthetic labels, measured values and row density differ from the Kaizen source while preserving its selected header hierarchy and the existing Console shell. The incomplete-measurement disclosure remains because the fixture cannot truthfully claim complete capture.

Fixture comparison: passed. Overall handoff: incomplete. These screenshots do not prove real collector latency, shared-live measurements or full assistive-technology behavior. Shared Console comparison, serving-source verification, exact normal-release qualification and a qualified delivery receipt remain required; earlier source48 acceptance does not cover this UI.

final result: incomplete

## Agent hub Guided Handoff — 2026-11-28

The Console candidate lets an administrator create a private hub key, connect an agent, open a room and watch each recipient acknowledge a message. The selected reference is Guided Handoff, option 1, sketch `s7c9541110c4d4e13` in continuation revision 2 of `console-agent-hub`. Selection decision `n649ce019626787d8` retains the design history.

1. **Open the shared Agent hub.** The shared Console returned its Projects page. Its navigation has no Agent hub entry, and its installed API does not recognize the room-list operation. A masked header crop and the read-only observation are retained with the audit. The four-step journey requires a new shared installation.
2. **Create a key on the isolated first-run screen.** The comparison uses one light-theme English window and the 1487 × 1058 raster dimensions of the selected image. The sketch describes the intended viewport as 1440 × 1024. The step rail, selected first step, single blue generation action and one-time warning are all visible. The existing Console navigation and the local-agent link reflect the real entry point and the ability to connect locally without a key.
3. **Connect an agent, select a room and watch delivery.** The isolated PostgreSQL-backed journey exercised local and remote registration, key rotation, public access controls, room selection, human replies, attachment handling and the receipt counts stored for each message. The complete run passed 28 checks. Six separate formal reports and manual receipts cover 268 screen states and viewport samples in light and dark themes. The 30 served UI assets match source commit `b6a3a42f77fe033a88144aae171753f64ea3a20c`.

The first manual pass found that the key reveal masked its instructions, an expanded command began below the viewport, and phone users had to scroll through setup guidance before seeing rooms or delivery status. The revised screen masks the key field alone, opens commands in a focused dialog and puts the selected room and its actual acknowledgment count or empty state first on phones. Reviewers inspected all 268 new viewport/full-page pairs. No blocking manual finding remains on this candidate.

The focused first-run comparison found two P3 polish items. The generation button is about 288 × 57 pixels and uses a lock icon. The reference uses a key icon and a roughly 365 × 62 pixel button. The supporting type and spacing are also denser in the candidate. Both captures show one readable primary action. The other steps, phone layouts and dark theme have behavioral and visual evidence from the candidate. The selected sketch depicts the light desktop first-run state only.

The linked Coordinator UI outcome `p7ccc884f14da8f25` records the private evidence location. Audit `agent-hub-console-20261128/visual-review/final/design-comparison` retains the selected source, isolated render, full and focused comparisons, diagnostic shared header and machine-readable result. The companion `frozen-receipts/manual-and-user-interface-evidence.json` index binds all six receipts and 536 screenshot hashes. The release and recovery work remain attached to `pe16a9a20414f613e` and `pddba58a3f69121a3`.

| Evidence | SHA-256 |
| --- | --- |
| Selected source, `02-selected-source.png` | `2fe49c24e5407b082fbd5c766f4e4a1e6e56100afb7ecb72ee669ce4d2d46b06` |
| Isolated render, `03-frozen-first-run-light.png` | `bf07ff4edc3b0f5540ffce861db11337d348317ea6e65427b31f246bda8f8de0` |
| Full comparison, `04-paired-full.png` | `c356f6426c94d58abc1ad0672d4ceda4b8e0e9c0f6e61dc9e09ac520b0117c20` |
| Focused comparison, `05-paired-focused.png` | `10a82d90c17c3c015cbd4dbaf2f3bf2c88c5022857c73220dc4c8ddb18a5102b` |
| Shared-surface audit receipt, `audit-receipt.json` | `2c23bc8e8659457f780d6a405e3eb04d78e6f78cb0ac4cfc28073e1a85e67247` |

**final result: blocked**. The shared server needs a verified recovery path before it can serve the candidate. Once it does, repeat the rendered comparison on that server, verify the installed source and obtain the qualified delivery receipt.
## Unified project shell navigation

The owner selected option 2, the light desktop Sketches collection with a
searchable Projects rail and a shared project directory. Coordinator retains the
original as sketch `sa0f8f5fdf2bdd167`, SHA-256
`77ab5629de4f05976bda19000418e43fc6271c7619056610db448d8487f2ec89`.

On 2026-12-03 the shared HTTPS Console served review commit
`1b60581ef8ced3c094eb75b0fd23393539315a41`. Two fresh formal runs covered the
empty collection and expanded search filters at 390, 760, 1050, 1440 and 1487
pixels in light and dark themes. All 20 checks passed, and the separate manual
review accepted every viewport and full-page screenshot pair. The largest
content paint over those local shared-server visits was 276 ms.

### Product Design audit

1. Open Projects. The searchable rail and the project chooser displayed authorized projects.
2. Select a project. Its name appeared above Overview and its row was highlighted in the rail.
3. Open Copies. The active Source link changed and the same project stayed selected.
4. Choose Design → Sketches. The gallery opened directly. Its search and Details controls appeared above the empty collection message.
5. Open Details. Current selection, Legacy archive, State and Theme were readable. Escape closed the filters and returned focus to Details.
6. Switch to a project with published sketches. The title and highlighted rail row changed, Sketches stayed active, and the new collection contained cards.
7. Go back and reload. The first project's empty gallery and selected link returned.
8. Open Project views on a phone. Overview and all six groups fit in the viewport. Sketches remained identified by its underline and current-page state.
9. Open Projects on the phone. The drawer took keyboard focus at Find project and exposed the selected project.

At the artwork's 1487 × 1058 viewport, the rendered rail was 247 pixels wide.
The project directory began at y=146, the search row at y=404 and the empty
message at y=466. The header, active indicators and group order matched the
reference. Real project names and collection counts came from the shared
Console. The selected reference depicts the light desktop state. Dark and
compact states were reviewed against the same navigation behavior. Account
identity and private record content were masked in retained captures.

The audit found one P3 difference. The desktop Console brand and menu button
are slightly smaller than in the artwork. Both remain legible and operable.
There were no P0, P1 or P2 findings. Earlier testing found two issues that were
corrected before this comparison. Links now stay readable when the pane is
narrow and outgoing project controls become inert while a new project loads.

The light formal run is `formal-web-ui-mx783w84-93625f2f`. The dark formal
run is `formal-web-ui-mx7842qc-420101ad`. Their manual receipts and all nine
journey captures are retained in the same project evidence bundle. The
desktop comparison image SHA-256 is
`8d053cbcb89224e3953fb23057f5bb4c056dbe9c481ba181ecd92a37d3b4e275`.

final result: passed

## Agent hub inbox • 16 December 2026

### First comparison • hub-inbox-20261216-A1

**P2 on the phone conversation.** At 390 px the message menu could wrap onto
a line by itself. A fine pointer hides it between uses, leaving 32 px of empty
space between Scout and the message. Two of five messages in `02-reply.png`
had this problem. The controls stayed reachable, so the geometry tests and
manual review passed. The added resize check reproduced the two displaced
buttons. Reserve an end column for the menu, let the receipt wrap independently
and keep the menu visible on narrow screens. Recheck both themes and the
width transitions before accepting the change.

The source is `hub-inbox-20261216-A1/00-selected.png`, sketch
`s5524711960c6d28e` in revision 5 of `console-agent-hub`. Its decoded pixels
match the owner's attachment. Decision `n1effb6a9c8a6f55c` selects the inbox.
Decision `na307cfb6f68b7511` keeps a single key. The candidate was
`009e9dec0b01904491d70e125d5909560681f895`. The real edge and isolated
PostgreSQL authority served the English administrator journey in Chromium.
The light desktop comparison uses the private Release checks room, 27 rooms,
four members, five messages, a PDF and two of four acknowledgements.
Both frames are 1487 × 1058 at one pixel per CSS pixel with no browser frame
or rescaling. The identity field is masked. All six formal and manual receipts
in `browser-20` passed before the product audit, covering 346 initial and
full-page pairs. The new comparison captures also show empty field prompts
that the formal privacy pass conceals.

1. **Find a room.** `01-rooms.png` and `pair-full.png` show the selected row,
   conversation and composer together. `pair-navigation.png` and
   `pair-rooms.png` show a matching 68 px Console bar, 84 px hub bar, 433 px
   room list and 52 px search field. More rooms continue below the sample.
2. **Read and reply.** `pair-reply.png` and `pair-composer.png` show a
   62 px composer at the bottom, a visible receipt and an actionable PDF.
   `02-reply.png`, `06-dark.png` and `07-dark-phone.png` document the
   responsive finding. The shared sender is **Console** because a post
   cannot identify an individual viewer. Agent receipts and a separate
   download action support the delivery and attachment journeys. Timestamps
   come from the fixture.
3. **Find agents.** `03-agents.png` distinguishes recent presence from idle
   registrations with text and color. The explanation keeps idle access clear.
4. **Manage the key.** `04-hub-key.png` and `05-key-rename.png` show one
   shared credential, consequences for remote clients and a visible focus
   ring. The one-time value stays masked in retained evidence.

Inter with a system fallback uses a 30.5 px title, 33.5 px room heading and
21.1 px body on 30.6 px lines. Browser text has sharper edges than the
illustration. The first message starts at x542. The bottom action starts
within three pixels of the target. Selected mint samples are `#e0f2f1` and
`#e1f2ef`. The solid teal button uses `#087e75`. Flat borders, restrained
radii, crisp Tabler icons and colored initials preserve the hierarchy.
No additional artwork is required. The source does not specify the phone,
dark theme, directory or key states. Their comparison uses the functional
requirements. The isolated evidence does not establish a shared rollout.

The A1 image manifest has SHA-256
`df545be18b4c8eb57fc9f121fd887a471052203ab6f08d7d6dae7e5caee80789`.
The original phone capture has SHA-256
`b88ccccca50b167d02ce373516708d1695b1b9953677f257199bc9cc6ce67f43`.
The comparison and review history belong to the three inbox outcomes under
`p7ccc884f14da8f25`.

final result: blocked

## Agent hub inbox • 16 December 2026 • hub-inbox-20261216-A2

**The phone menu now stays beside the sender.** The reply and the attachment
move up into the space previously reserved by two empty lines. The A1 P2
finding is fixed. There are no remaining P0–P2 findings in the isolated
comparison. This review covers the candidate and precedes shared deployment.

After the resize regression failed on the original code in run 21, the
corrected candidate passed that check in 22. Run 23 repeated the full matrix
on `08f75d3755a0147348797bbe57c7a12d4896a980`. All 36 journeys and all
346 fresh browser cells passed. All 346 viewport and full-page screenshot
pairs passed manual review and independent receipt validation before the
comparison. The six formal runs have the prefix `formal-web-ui-`.

| Access | Light | Dark | Cells per theme |
| --- | --- | --- | ---: |
| First visit | mxq851f3-19c169a2 | mxq85978-4f6fe2a5 | 12 |
| Administrator | mxq85urx-a77b3267 | mxq8874t-8a3f1d25 | 121 |
| Viewer | mxq8af0l-907ec14c | mxq8b6bx-2bcff45f | 40 |

The current source remains `s5524711960c6d28e` at revision 5, confirmed again
before this comparison. The A2 evidence directory holds the files below.
`00-selected.png` matches the supplied image pixel for pixel. The browser
captures use the A1 test setup and state, after the fonts loaded. The source
and rendered desktop are both 1487 × 1058 at DPR 1. Supplemental captures
make the empty field prompts visible while masking the account.

1. **Find a room — passed.** `01-rooms.png`, `pair-full.png`,
   `pair-navigation.png` and `pair-rooms.png` preserve the 68 and 84 px
   bars, 433 px list, selection and search. Inter and the outlined icons
   give the tabs slightly narrower labels. The room list continues to
   scroll independently.
2. **Read and reply — passed.** `pair-reply.png` and `pair-composer.png`
   preserve the author, text and action hierarchy. The shared Console label,
   receipt counts, download, timestamps and additional list entries follow
   the data and access rules described in A1. The composer begins at
   (464, 958). Compare A1 and A2 `02-reply.png` at 390 × 844. All five
   menus align with their authors. `06-dark.png` and `07-dark-phone.png`
   preserve contrast, the attachment and the composer at the shorter height.
3. **Find agents — passed.** `03-agents.png` orders the recent registrations
   first and explains the time window. A text badge distinguishes idle agents.
4. **Manage the shared key — passed.** `04-hub-key.png` separates changing
   the name from rotating or revoking access. `05-key-rename.png` shows
   the selection, focus ring, effect of a rename and both actions without
   horizontal overflow.

The A2 image manifest has SHA-256
`ed0f9769dfaea01cce967c1ae8b6d75c06e255090d4ec838aca46eba088c11b4`.
The receipt manifest has SHA-256
`ac5d9a4cd53892d8660bb2e6323edea5e5e1d8d22522f4789d9c940727294bb3`.
Both belong to the three hub outcomes under `p7ccc884f14da8f25`.

Isolated Product Design comparison final result: passed

### Shared Console verification

The shared build needs the matching database migration, authority, edge and
Console. Verify its source identity and rendered journeys together before
claiming a live handoff. The isolated screenshots establish no live result.

final result: blocked

### Agent hub after the Console startup repair, December 16

The inbox still opens with the newest messages and the reply box together.
The first comparison, A3, covered the earlier candidate. Startup changed
files shared with the inbox, so A4 used a fresh browser run. An earlier
review had exposed selected sample text in a screenshot of the rename field.
The corrected screenshot tool masks it while preserving the focus outline.
The A4 run used that correction and the startup repair together.

All 346 cases passed across 36 journeys. Manual review covered the initial
and full captures for every case and checked all 47 source files. The IDs
below omit the common `formal-web-ui-` prefix.

| Access | Light | Dark | Cases per theme |
| --- | --- | --- | ---: |
| First visit | mxqr2qqe-0645d18b | mxqr2xlz-a308de8d | 12 |
| Administrator | mxqr3h81-1e2af5a0 | mxqr5r6f-4afadca4 | 121 |
| Viewer | mxqr82y0-b16c2269 | mxqr8w8y-ea4a7d09 | 40 |

The small confirmation windows leave most of the background visible.
The dim layer, title and choices make each decision clear. The image
preview keeps its original colors in both themes. A separate keyboard
check reached the final instructions on the phone and returned focus on
close. Viewers can open connection help and inspect message counts.
Only administrators see the key and removal actions.

For Product Design review `hub-inbox-startup-a4`, the current selection
was still `s5524711960c6d28e`, revision 5. Compare A2 `00-selected.png`
with A4 `rooms.png` at 1487 × 1058 in light mode, DPR 1. The headers end
at 152 px, the list spans 433 px and the first avatar starts at 310 px.
The browser shows the actual sender, times and remaining acknowledgements.
The partial count sits below the message with a check mark. Text and
outline icons differ slightly from the drawing. The separate PDF download
adds space before the last post, which still fits above the composer at
958 px. The `reply.png`, `night.png` and `night-phone.png` checks keep the
file, counts and Send visible at desktop and phone sizes. No P0–P2 issue
remains in this comparison.

The comparison record links the source image, four captures, geometry,
journey checks and findings. Its SHA-256 is
`9928d6bb3878cdddee625e2e134b3b31712319c8c67c4f508bcaa60ee6a3e7de`.
The shared Console check and delivery receipt belong to the same parent
outcome, `p7ccc884f14da8f25`, after installation.

Isolated Product Design comparison final result: passed

## Performance keyboard controls and Health loading — 2026-12-17

The Performance breakdown used to cover the next control after a keyboard
user moved away. Enter or Space opens it. Escape returns focus to the
number. Tab moves to Exact values and Shift+Tab moves back to Recorded
when leaving Period. Both moves close the breakdown and show the new
focus outline.

Manual review caught a second problem after the first 84 browser cases
passed. At 1523 px, the count of additional activities crossed into the
next chart. At 927 px it touched the divider. The text inherited an
8 px column intended for a colour marker. The chart now reserves that
column only for entries with a marker. The new text measurement caught
the defect in 14 of 14 English cases. Checking all 47 languages, seven
widths and two themes found 602 overflows before the fix and none after.

The replacement run covered 84 cases in light and dark modes. The two
reports are `formal-web-ui-mxqt91l1-3e1b8adc` and
`formal-web-ui-mxqtaent-f51cc7d7`. All 168 initial and full-page
captures passed manual review. In both phone themes the keyboard and
wheel reached the last column of the 40-row table. One initial return
measurement caught the scroll one pixel before the start. A repeat
observed both endpoints at 0 and 234 px. The page itself stayed within
390 px.

### Performance comparison

Product Design review `health-performance-20261217-a3` used the current
selection `s5f8db40349080d73` at revision 9. Compare the source with
`reference-dark-settled.png` at 1523 × 1033 and
`full-dark-settled.png` at 1810 × 1226. The four summaries share a
79 px band with the range controls. The period, coverage notice, two
charts and first six activity rows fit at the reference size. The
current project navigation is taller than the earlier repository tabs.
The test data has different activity names, totals and missing prices.
The outline and amounts remain legible in `reference-dark-period.png`,
`phone-dark-lifetime.png` and `phone-light-dismissed.png`. The count
fits on its own line at 1523 px. The two Exact values controls can then
sit one line apart, a P3 spacing difference. No P0–P2 finding remains
for this change.

### Health incident strip

Health previously moved the charts by 5 to 16 px when the incident count
arrived. The collapsed strip now reserves 57 px. On narrow screens the
title can wrap next to View dismissed. The host and repository headings
held their positions with the incident and history requests delayed
separately. The same action kept keyboard focus while resizing the
expanded view from phone to desktop and back.

The 36 settled cases passed under `formal-web-ui-mxqsh393-a3cbb927`
and `formal-web-ui-mxqshixs-ae4251ea`. The 18 waiting cases passed
under `formal-web-ui-mxqtc0w9-042df774` and
`formal-web-ui-mxqtc6wz-209832d7`. Manual review covered all initial
and full-page captures. The review used the same user interface files
and verifier as the combined candidate.

Health has no current selected sketch. The same review retained three
historical comparisons to check the recorded behaviour. The dark desktop
captures `incident-dark-1487-open.png` and
`incident-dark-1487-collapsed.png` keep the list and details side by
side or show just the strip above the charts, as in
`s6434256fdab0b3d1` and `s6a1aa030267029d0`. The dark phone capture
`incident-dark-427-open.png` shows the explanation below the selected
incident as in `sbdb2c8aa3abc5ea4`. At double density the capture is one
pixel wider than the historical image. Active and Dismissed filters take
more vertical space, and Details & logs sits below the primary action.
No current design approval is inferred from these historical images.

The comparison manifest for `p3ce442bab74d587f` and `pa6bf5968629675cf`
links the original images, 36 captures, six formal and manual reports,
interaction checks and the earlier rejection. Its SHA-256 is
`fdce611dd01d1601f218ac91b85da85fc6ecf1ce2b29919a124cfdc5e83c5445`.
The shared Console and delivery checks follow installation.

Isolated Performance comparison and Health behaviour review passed.

## Progress, deployment status and translated reports — 2026-12-17

The Progress report now distinguishes the pass rate for the whole period from
the rate for a single point. With 21 passes in 23 runs the heading reads 91%
even when the last bucket contains only passes. A dash means the source has
no measurement. A recorded zero stays visible. The deployment list marks a
saved state separately from a recent observation.

### Product Design review `audit-dc2-progress-20261217-a4`

The isolated candidate passed 1,046 browser cases in 194 runs. Manual review
covered each viewport and full page. The comparison record binds the two
captures for each case to its check, manual decision and source. The
identifiers below give the first 12 digits of the viewport SHA-256 values.
The selected images and renderings share their dimensions, theme and state.
The project directory uses the newer approved layout across all reports.

1. Open Atlas and search its empty Sketches collection. Compare
   `sa0f8f5fdf2bdd167` with `feff32e2f9de` in light mode at 1487 × 1058.
   The 247 px project rail, underlined tab and search controls align with the
   reference. The editable project description and names reflect the fixture.
   The Details popup opens inward on phones.
2. Select the clock-divider branch, show its commits and review removal.
   Compare `s3ab8fce40b07f39e` with `8529a5d33dcd` and `5c0feef5cd54`
   in dark mode at 1487 × 1058. One line links the verified copy. Three
   actual commits expand under the branch. The taller directory moves the
   details below the initial view. Both panes scroll to the selected rows.
   The phone editor scrolls to Save. A blocked review shows the reason
   with no destructive action. A separate privileged fixture exercised
   removal of a preserved copy and confirmed protection of unsaved changes.
3. Select only the five legacy volumes. Compare `s7b4de24cfd2223ad` with
   `f6d4e7e42db3` in dark mode at 1487 × 1058. The inspector explains the
   focused volume, total and permanent loss above Delete. Active and unknown
   items stay separate. The actual policy and rounding give 7 and 30 days
   and 170 GiB. Additional captures show the filters without the input mask.
   A late lease withdraws eligibility and Escape returns focus.
4. Read seven days of Performance data without rates. Compare
   `s5f8db40349080d73` with `bb9b59af716e` and `6625bcfd135c` in dark
   mode at 1523 × 1033. Four summaries, the coverage message, both charts
   and six rows fit. Category mix and amounts follow the source. The focus
   ring remains visible. Escape and both Tab directions close the breakdown.
5. Read the private Release checks room. Compare `s5524711960c6d28e` with
   `973a27324ee1` in light mode at 1487 × 1058. The selected room, four
   members, five messages, partial acknowledgement, PDF and empty composer
   fit. Sender names, times and remaining counts follow the fixture.
6. Open Progress directly, navigate all four series, switch interval and
   language and inspect the table through a refresh. The same UTC point
   stays selected when present. Week and hour charts name the correct unit.
   Phone charts pan within the report. The confidence text wraps clear of
   the task count.
7. Compare saved and observed deployments. Check empty and partial Usage
   results, keyboard return from the checkout selector, Health and startup.
   Status qualifiers and controls remain visible. These states and Progress
   have no separate selected visual target.

The first inspection found overlapping forecast text in Cyrillic. After the
fix, both loading and settled checks passed at 17 widths in 47 languages.
The hour and week checks caught a fixed day heading, now corrected. Slow
responses and paints invalidated initial runs. Repeat runs covered each
affected group in full at the original limits, including all 346 Hub cases.

No P0, P1 or P2 finding remains. Two P3 details remain visible. History
repeats its heading and different legend lengths can place the two Exact
values links one line apart. The review used synthetic data, masked private
fields and keyboard checks. It does not certify every translation or all
assistive technologies. Shared Console and source checks follow installation.

The comparison bundle for `pfdc432072d9d03e4` has SHA-256
`3167b75421722a0c70014b96d8353f4ae61bc5f51c1039f688f29cdbe8bc2883`.
The tracked Console file manifest has SHA-256
`7a176607f26131b3c93f27c08a4de4ea6d7bd2a5afa1973a2d51300e115f971e`.

Isolated Product Design comparison final result: passed

### Repeat comparison after shared Performance changes

The integrated Console at `92baa0ba` passed the same 1,046 cases in 194 runs.
Manual inspection covered the initial view and full page for every case.
All five approved targets above remained current. Review
`audit-dc2-progress-20261217-a5` compared those targets at their original
sizes and themes with the following captures.

| Journey | Viewport SHA-256 prefix | Result |
| --- | --- | --- |
| Atlas and Sketches | `32ef2d8a30f5`, phone `c97da342291c` | Search and Details stay within the project directory. |
| Clock-divider branch | `f4dcfc2944e9`, `5d4dcd899d47` | The link reaches the active copy. The three commits and editable details remain reachable after scrolling. |
| Five retired volumes | `f6d4e7e42db3` | The warning precedes Delete. Sixteen additional views show the inspector and filters without the background mask. |
| Seven days of Performance | `bb9b59af716e`, `6625bcfd135c` | The summary, missing rates, charts and six rows fit. Keyboard focus opens the period total of 6,400,000 and its breakdown. |
| Release checks room | `4f9799423abe` | The acknowledgement, attachment and composer fit. Scrolling reveals further rooms. |

Two slow paints in keyboard navigation and one in the observed deployment
view required fresh runs of each affected group. All passed at the original
limits. The two P3 observations and the comparison limits above still apply.
No P0, P1 or P2 finding remains. The paired evidence for `pfdc432072d9d03e4`
has SHA-256 `5f065c0ce940f44be28aec51f738f953d62d304c7d2e3136f80c7db8d5142980`.
The tracked Console file manifest has SHA-256
`1da238040a937588436ad3ed9570d341c518815817c153363ffee290cfa4c464`.

Isolated Product Design comparison final result: passed

### Current tool outcomes and primary checkout coverage

The live Usage check exposed missing labels for blocked, cancelled and
incomplete tool calls. The fixtures had exercised only older outcome names.
The project check could also finish without finding a primary checkout on
the first page. The new fixtures cover both failures. The live check now
requires a protected primary in the selected branch's own repository.

Review `audit-dc2-tool-outcomes-20261218-a1` covered 194 successful runs
and 1,046 pairs of viewport and full-page captures. Manual review included
16 additional Storage captures. The initial general run and two Agent Hub
runs exceeded timing limits. Fresh complete runs passed at the original
limits. The browser suite for the 47 languages passed 49,507 checks.

The five current targets are unchanged. The table gives SHA-256 prefixes
for the matching viewports and supporting captures.

| Journey | Captures | Observations |
| --- | --- | --- |
| Atlas and Sketches | `32ef2d8a30f5`, `feff32e2f9de`, phone `8163c43719cc` | Search, Details and the empty message follow the directory. Project names and description vary with the fixture. |
| Clock-divider branch | `81b6b0226b67`, `bd49f448fc79` | The selected branch links to the active copy. Show commits opens three rows. The larger directory puts details below the initial view. |
| Storage inspection | `b73adeead703` | The inspector explains the focused volume, summarizes the five selections and warns before Delete. The total rounds to 170 GiB. |
| Seven days of Performance | `bb9b59af716e`, `6625bcfd135c` | Both charts, six activity rows and missing rates fit. Keyboard focus reveals 6,400,000 input tokens and the component values. |
| Release checks room | `ec840d7e5a1b` | The selected room shows four members, five messages, an acknowledgement, results PDF and an empty composer. |

The two P3 observations above remain. No P0, P1 or P2 finding remains.
This change translates the existing tool outcomes. The historical design
for model pricing and refresh controls is outside its scope. The previous
comparison limits, including privacy masks, synthetic data and language
coverage, apply. Check the installed version separately against actual data.

The evidence for `pfdc432072d9d03e4` has SHA-256
`f2c1ca826ad4aa8a7169c419bdd6895c6170ecc01c8658ac6bea5928ddf848a9`.
The tracked Console file manifest has SHA-256
`ee0759977df8e1aeab4fa1ffacf2f33f134dd5d49759c20d37968c6993fc6537`.

Isolated Product Design comparison final result: passed

### Current branches during checkout inspection

In Copies, a refresh used to leave the displayed branch at an old commit
until every checkout had been inspected. A partial result could leave the
old commit on screen indefinitely. The Git and PostgreSQL scenario now
checks that the new commit appears during a slow inspection. After a
partial result, successful updates remain visible alongside the error.
Retry starts a new refresh. The selected branch, search and unsaved editor
survive the update. The new test waits for inspection to finish before
asserting whether the checkout is dirty.

Review `audit-dc2-refresh-20261218-a1` covered 194 successful runs with
1,046 viewport and full-page pairs and 16 supplemental Storage captures.
Two timing failures led to a complete rerun of the 15 general suites.
The fifth full Agent Hub attempt met the original limits. Earlier failures
remain available for diagnosis. All 40 Explorer interactions passed.
The comparison used the same five selected designs as the previous review.
The table identifies fresh captures by their SHA-256 prefixes.

| Journey | Captures | Observations |
| --- | --- | --- |
| Atlas and Sketches | `32ef2d8a30f5`, `c24758bf434a`, phone `8163c43719cc` | The 247 px rail and directory align with the design. Search and Details share a line below the input on phones. |
| Copies during refresh | `4cb1858e7a6b`, `49397c177af5` | The clock-divider row connects to its one active copy. Show commits opens three rows. The refresh message and remote verification state stay distinct. The taller directory puts details below the initial view. |
| Storage inspection | `b73adeead703` | The focused volume appears above the five-volume total. Both protected databases and uncertain backing data remain outside the selection. |
| Seven days of Performance | `b1d5d034fad1`, `b86a1fd3d101` | The compact controls, two charts and six rows fit. The focused period shows 6,400,000 input tokens, 640,000 cached tokens and unavailable prices. |
| Release checks room | `dd5b5485bba1` | All five messages, the two-of-four acknowledgement, results PDF and composer fit beside the list of 27 rooms. |

No P0, P1 or P2 findings remain. The repeated History heading and
uneven Exact values link spacing remain P3. The same fixture, language
and privacy limits apply. The shared Console and installed source
require separate live checks.

The evidence for `p4cae4d0093c8905e` has SHA-256
`679095c5b9997f5477adc08b68cd1c17dabf95becdff4ee79992faca22b32793`.
The tracked Console file manifest has SHA-256
`ef2ca975f7eb6ef4ca931b456a017f2d9cdf331a71a14c340ea520dfad8ae71f`.

Isolated Product Design comparison final result: passed

## Servers inspector • 2026-12-18

Product Design audit `servers-inspector-20261218-5` passed. Coordinator
decision `n2ecbbe855e162d46` records this comparison for `pa8e3c3d8572f1b73`.
The user selected option 2, **Inspect one machine**, in the initial display
order. I reopened the active source from the continuation set before review.
The original remains in Coordinator as `s098d5478b6e49bd0` in batch
`k8f5ca6a58d2dd1a9`, selection `n4b160ab95d9268b0`. Retrieve the immutable
PNG with `design.sketch.image`. Its SHA-256 is
`0861fcbc402e342e053334e8a1386e6a177a041adc5416d0d05304ee024fc4c5`.

### Visual comparison and journey

1. **Find a server and inspect its queue.** At 1511 × 1041 in dark mode,
   the reference and render both show five servers, Forge selected, two
   active jobs and a quiet benchmark waiting. The inspector starts within
   two pixels of the target at the top and left. The status text, mint
   selection stripe, separate headings for running and waiting, resource
   values and pause explanation all fit above the fold. The dark surface,
   light type and teal primary action match the intended hierarchy. The
   Console keeps its own header, font, search and menu icons. No artwork
   substitutes for a control. The extra menu holds removal. Accurate binary
   units replace the generic disk and memory labels. The row omits a separate
   thread count because only the schedulable count is available.

   ![01. Forge selected, two jobs running, one waiting](design-qa/servers/01-servers-forge-dark-1511.png)

2. **Inspect remote projects.** Moving right from Queue with the keyboard
   moves the focus ring and underline together. Names replace the jobs in
   place. There is no edit control. Switching to a shorter panel keeps the
   tab strip still.

   ![02. Read-only projects with keyboard focus](design-qa/servers/02-projects-1511.png)

3. **Check a paused machine.** At 900 × 1024 the light theme keeps the
   server list beside the meters. The yellow label, availability answer,
   resume action and existing device reservation tell the same story.
   Pausing preserves active jobs and reservations.

   ![03. Paused worker with an existing reservation](design-qa/servers/03-paused-900.png)

4. **Identify stale readings.** At 390 × 844 the searchable list is above
   the inspector. Travel shows the last contact time before any saved
   measurements. Text identifies the state independently of the indicator
   color. An unconfirmed change stays pending.

   ![04. Offline machine and last report](design-qa/servers/04-offline-390.png)

5. **Browse devices on request.** The modal names the destination, OS and
   availability. Retry recovers from a failed lookup. Selecting a device
   leaves the inventory unchanged until confirmation.

   ![05. Tailscale candidates before enrollment](design-qa/servers/05-browse-900.png)

6. **Confirm or cancel.** The phone dialog shows an editable name, SSH
   target, back action and explicit submission. Focus starts at the name.
   Escape restores the opener. Duplicate names stay editable. An unsuccessful
   write preserves the draft. The viewer path hides the menu entry and
   makes no inventory request.

   ![06. Review before adding a host](design-qa/servers/06-review-390.png)

### Evidence, iterations and limits

Formal Chromium runs `formal-web-ui-mxtal5u9-e47eeb5d` (dark) and
`formal-web-ui-mxtandrw-051fb1be` (light) each passed 128 of 128 cells.
Both manual reviews passed on all paired captures before this audit. The
first pass found a 105 px shift on phones when switching to Projects. A
minimum panel height and a regression check now protect that transition.
Intermediate timing failures remain in the private evidence. The fifth
candidate passed the original thresholds. Each theme recorded 30 scroll
warnings. On compact screens the list scrolls within the page to keep
the inspector reachable. The selected row and panel remained accessible.

The audit compared the original and the rendered desktop at native size,
then examined list selection, tab focus, meter labels, warning placement
and dialogs up close. All 93 interaction checks passed. Desktop used
the authenticated shared Console URL with candidate assets supplied to
that browser and intercepted execution calls. Tablet and phone used the
isolated Console. A second run reproduced all 93 checks in isolation.
The six public captures above are from that isolated run, with synthetic
data and the identity field masked. Each has a SHA-256 sidecar. Captures
use one pixel per CSS pixel. Only step 1 has a user-selected image.
Steps 2–6 check continuity, accessibility and behavior. This is a visual
and keyboard review, without screen-reader certification or a physical
device study. Live source and connection checks belong to deployment.

No P0–P2 finding remains. A P3 discoverability risk remains on narrow
screens where the two buttons use icons with accessible names. Keep the
visible labels on wider screens and monitor confusion between browsing
and adding.

Final result: passed

## Console recovery and settings • 2026-12-18

Product Design audit `audit-dc2-console-recovery-544` covers the existing
Console screens affected by the maintenance release. It follows the kept
designs and the decision to retain the Policy Matrix (decision 243).
The interrupted download fix changes startup behavior without adding a view.

The reviewed implementation is `fe5158e525c22f785848713fd2e5be547e007b1b`.
Its Console tree is `38f589b27437dc4f7b2bd7e9e825812a34cb1ae2` and its edge
tree is `74d9884706812b0e121b04d72390e6b949ae04c5`. Those trees identify
the files under review independently of changes elsewhere in the release.

Before comparing the images I checked the active selections for steps 1–6
and verified the bytes of each source image. I compared the complete browser
viewport with the selected source at matching theme and dimensions. For
Settings I also inspected the 1487 × 1058 source raster at its declared
1440 × 1024 logical size. Each step links the unedited viewport capture from
the isolated browser run. Each adjacent provenance file names its generator
and records its dimensions and SHA-256. Full pages, manual decisions and
observations are retained under the same run IDs.

### What the user can do

1. **Open the selected project’s Sketches page** — passed.

   Atlas stays selected in the 247 px left rail. The seven groups, teal
   underline, visible search, Details control and empty collection agree
   with the light reference. The subtitle and pencil give project context
   and an edit entry point. At phone widths the search and details controls
   stack without obscuring navigation.

   Reference `sa0f8f5fdf2bdd167` (light). Run
   `formal-web-ui-mxtdju6d-492781e0`, `cell-0005`, 1487 × 1058.

   ![Atlas selected with Sketches underlined and the collection controls visible](design-qa/console-recovery/01-project-shell.png)

2. **Trace a branch to its checkout** — passed.

   The clock-divider selection highlights both trees. The line ends at one
   verified local copy. The example build has no proven link, so there is no
   second line. The inspector remains reachable by scrolling under the
   taller shared header. The text distinguishes a ready checkout from a
   remote refresh still in progress. Opening history, cancelling an edit and
   returning preserve selection. Primary edits stay protected.

   Reference `s3ab8fce40b07f39e` (dark). Run
   `formal-web-ui-mxtdge1q-8a18e590`, `cell-0003`, 1487 × 1058.

   ![Dark project trees with clock-divider connected to the verified local copy](design-qa/console-recovery/02-project-explorer.png)

3. **Inspect a complete routing profile** — passed.

   The dark screen keeps scope, harness and freshness together above the
   six-column table. The view now contains all 13 roles. Each row has a
   readable label and its identifier. This closes the earlier three-role
   comparison gap. Scope and source labels distinguish inherited rules from
   overrides. The fixture saved and reloaded choices, kept unedited roles
   inherited and cleared incompatible efforts. Changing a routing-only
   harness did not switch providers. The controlled discovery check found 12
   models and 69 supported pairings. The formal captures mask field values.
   The interaction checks read the controls directly.

   Reference `sa69a7f252db8c65d` (dark). Run
   `formal-web-ui-mxtdbirs-702e24d2`, `cell-0014`, 1440 × 1024.

   ![The global policy matrix, fresh capability status and 13 role labels](design-qa/console-recovery/03-agent-settings.png)

4. **Check a storage selection before removal** — passed.

   The five eligible volumes in the legacy group carry checkmarks, a Safe to
   delete label and an individual reason. Two current databases and
   uncertain backing data remain outside the selection. The inspector
   identifies one item above the total, with a separate Protect action and a
   permanent deletion warning. The displayed 170 GiB rounds 169.7 GiB.
   Retention values follow the configured policy. Selection and removal
   tests used isolated data.

   Reference `s7b4de24cfd2223ad` (dark). Run
   `formal-web-ui-mxtdcn2m-1609078b`, `cell-0002`, 1487 × 1058.

   ![The five verified legacy volumes selected with current data protected](design-qa/console-recovery/04-storage.png)

5. **Read recorded Performance figures and inspect a period** — passed.

   The seven-day selection shows 32M recorded and 6.4M for the period. Text
   identifies missing rates and missing activity detail. Two charts and six
   rows remain visible. Different sample figures, the shared navigation
   height and legend wrapping explain the vertical differences. Keyboard
   inspection, Escape, next and previous period, and lifetime detail retain
   their context. Exact values remain available independently of color.

   Reference `s5f8db40349080d73` (dark). Run
   `formal-web-ui-mxtdmyti-27e8f6b8`, `cell-0002`, 1523 × 1033.

   ![Performance for a week with recorded usage and missing prices disclosed](design-qa/console-recovery/05-performance-loading.png)

6. **Open the private Release checks room** — passed.

   The light inbox preserves the room list, message order, PDF attachment
   and empty composer. The sample contains 27 rooms, four members and five
   messages. Two of four acknowledgements are visible. Sender labels,
   timestamps and per-message receipts reflect the selected identity and
   current activity. Administrator, viewer and first-run paths keep their
   distinct controls.

   Reference `s5524711960c6d28e` (light). Run
   `formal-web-ui-mxtenlmu-087bb375`, `cell-0076`, 1487 × 1058.

   ![A private fixture room with recent messages and the composer](design-qa/console-recovery/06-agent-hub.png)

7. **Follow an incident through a width change** — passed.

   The compact incident strip leaves host capacity, trends and repository
   actions visible. Expanding, searching and changing width kept focus on
   the same available action. A failed save left the incident visible.
   Dismissal, recovery, recurrence, paging and viewer restrictions passed
   against an isolated database. Decisions 150, 151 and 153 define the
   desktop and phone behavior. The three older images below are historical
   comparisons. None was promoted to a current sketch.

   Requirement check (incident navigation). Run
   `formal-web-ui-mxtd4jnm-25c8e2c1`, `cell-0008`, 1440 × 1024.

   ![Collapsed incident strip with host metrics and repository actions](design-qa/console-recovery/07-health.png)

   **7a. Open the inbox on desktop** — passed. At 1487 × 1058 the
   collapsed strip (`s6a1aa030267029d0`, `cell-0010`) retains the attention
   count and access to dismissed items. Expanding it (`s6434256fdab0b3d1`,
   `cell-0020`) places the explanation next to the selected incident. Both
   timestamps have enough width. The current shell uses a menu and the
   shared teal selection color. The two recorded incidents use Active and
   Dismissed filters. Only the recorded response and supported deployment
   link appear, consistent with decision 151 on escalation evidence.

   ![Inbox on the left with the selected preview incident and four answers on the right](design-qa/console-recovery/07b-incident-desktop.png)

   **7b. Continue on a phone** — passed. The 853 × 1844 historical image
   `sbdb2c8aa3abc5ea4` corresponds to a 427 × 922 browser viewport rounded
   to whole CSS pixels. The selected row expands in place. The explanation,
   agent response, reason for involving the owner and next step precede
   the actions. Search and filters take extra height above the selected
   row. Details & logs follows the actions, so at 320 px a short scroll
   is necessary. Formal screenshots suppress input text and placeholders.

   ![Inline incident explanation with Open deployment, Dismiss and Details and logs](design-qa/console-recovery/07c-incident-phone.png)

   Dark run `formal-web-ui-mxtjwe60-636bc868` includes the phone capture
   in `cell-0011`. Light run `formal-web-ui-mxtjw1ru-87f0bf31` covers the
   same cases. Both repeated the entire Health matrix with the additional
   viewport. Search, focus across the 760 px boundary and the disabled
   Restore action were checked in the interactive journey.

8. **Recover an interrupted language download** — passed.

   One interrupted catalog request recovered once in the same page. Two
   transport failures produced the existing short explanation and reachable
   Reload button shown here. Reload restored the address, language and
   theme. An HTTP error and invalid JSON still followed the error path. This
   change only retries reads of static catalogs.

   Requirement check (startup recovery). Run
   `formal-web-ui-mxtd9dv5-74978e04`, `cell-0003`, 1487 × 1058.

   ![The persistent startup error and Reload control](design-qa/console-recovery/08-startup.png)

9. **Inspect a model on a narrow translated Usage page** — passed.

   In the Bulgarian phone view the highlighted model opens its figures
   directly below the list. The chart legend wraps without covering the
   bars. The price, provider tokens and request count stay readable. Missing
   input and output breakdowns use dashes. Inspection preserves the selected
   period. These figures come from a fixture and make no claim about an
   individual project’s current spend.

   Requirement check (localized inspection). Run
   `formal-web-ui-mxtdbvb0-16164227`, `cell-0002`, 390 × 844.

   ![A selected model and inline details in Bulgarian on a phone](design-qa/console-recovery/09-usage.png)

### Coverage and iteration history

The complete Chromium checks covered 19 suites, 202 runs and 1,158 required
cases. Each run reported fresh, complete, eligible coverage with zero gaps.
All 202 manual reviews passed. An independent check matched each of the
2,316 viewport and full-page files to the corresponding review digest.
The private index has SHA-256
`62193bb6adf4ab0baeb117ee702943e497dd6ef35da2c4140e2782cf1e624367`.
It also records the hash of each formal receipt, manual review and set of
observations. The sample images contain synthetic records. Live identities
and private project content are excluded.

The browser checks covered 48 project and profile interactions, 30 Health
checks, 36 Agent hub checks and 49,507 assertions across 47 enabled locale
entries. The locale count applies to the translated catalog scope. Features
declared to use the source language have no translation claim here.

Earlier testing caught a switch warning for a routing-only choice, a lost
selection after Save and a profile check that refused an ordinary read.
The corrected paths passed with provider and routing-only choices. A slow
tree render and a transient network change caused earlier browser failures.
The interrupted download was reproduced during repeated Hub loads. The
first regression run failed 16 of 537 checks. The corrected run passed all
537. All 240 subsequent Hub loads succeeded. In a separate stress run,
changes to the host network interrupted unrelated page resources. All 480
repetitions passed on an isolated loopback network. That experiment does
not establish recovery from every possible network outage.

The Hub verification also retained earlier response-time failures. The
complete fifth run passed 346 cases with the original limits. We checked
both themes, phone and wide layouts, viewer access and empty rooms. No
failed pass or reused capture contributed to the final counts.

### Readability, accessibility and remaining polish

The original headings, compact labels and type weights keep actions separate
from explanations. Teal focus and selection indicators follow the existing
Console palette. Icons, status text and numeric details still identify states
without relying on color. The selected sketches contain illustrative data.
The audit checked control order, visual hierarchy, spacing, asset placement,
responsive reflow, typed labels and keyboard behavior. It does not certify
screen-reader behavior or physical devices.

- P3. At the reference height the thirteenth Settings row and Save require
  scrolling. Make the end of the form easier to discover in a future layout
  review. The controls remain in document order without a fixed overlay.
- P3. A wrapped Performance legend can shift the Exact values link relative
  to its neighbor. Align the links when chart heights differ. Both controls
  remain readable and operable. The previously noted repeated History label
  remains a copy refinement.

### Shared Console comparison

The shared Console served release
`a106ac49c5af3dbb4be9acf1594ac3d6f77a5d86` on 18 December at 22:53 UTC.
The running edge and Console paths matched that source, as did ten
downloaded assets. All four protected origins returned the expected page
for an authorized request and redirected a signed-out request to sign-in.
The six current sketch selections and their image hashes still matched the
sources used above.

The read-only browser check covered steps 1–6, with a second pass through
step 3 at 390 × 844. It made 122 requests and passed 59 checks across seven
visits. All 13 private screenshots matched their recorded hashes and sizes.
The capture masks hide identities, project content and saved choices.
The private receipt `live-qa-279/receipt.json` has SHA-256
`5ac8e25007295bf08aadcce34a40fff049072b7cb39eaef9df7c810404264315`.

On desktop, scope, capability freshness and the six-column table match the
reviewed hierarchy. On the phone, roles stack under their labels and Save
changes has a visible keyboard focus ring next to Reset to defaults. Both
sizes showed 13 roles and 12 available models. Switching to repository
scope and reloading preserved the saved choices. Cancelling an Explorer
edit kept the same branch selected. Sketches, Agent hub and Storage opened
without changing data. Performance loaded a period total and the values
table. There were no browser errors, writes or horizontal overflows.

The preview and reviewed Console trees differ only in the language
download retry and its test. The successful-load layout is unchanged.
The failure and recovery cases in step 8 were exercised against the
reviewed implementation. Real saves, incident changes and storage
disposal used isolated fixtures. The deployment check must bind the
installed retry to its own release evidence.

### Final checklist

- All nine journeys have a verdict and a matching capture.
- Six current designs, the approved Health behavior and the startup and
  Usage requirements have been compared at the stated sizes and themes.
- Formal and manual receipts cover all required cases. The earlier failed
  attempts remain available for diagnosis.
- No P0, P1 or P2 findings remain. The P3 observations above are optional
  improvements.

final result: passed

## Telegram agent in Agent Settings • 2026-12-19

Product Design audit `audit-telegram-agent-20261219-1` covers the selection
recorded in Coordinator decision `n8724d1e801df572c`. The current source was
option 1, sketch `sc68f48d0e1a7cdd9` from batch `kb7b576c1154a9da2`.
Retrieve the original with `design.sketch.image`. Its SHA-256 is
`6fed3ae91427b22330024d6696eb960372e97d222fe3411ea8148fadf56046d3`.
The matching dark desktop render at 1487 × 1058 has SHA-256
`8ec0af9c1032330d98aa7f3f896d216e1f16c344049a1d6ce7d83f1706fdd3de`.

1. Open **Agent Settings** with Global defaults and Codex selected.
   The Telegram row sits between Scope and Work role configuration. Its
   title, explanation, vertical rule and two labelled fields match the
   original. Both GPT-6.3 Astra and Max are visible. The row starts nine
   pixels higher with the Console's existing spacing. The existing table
   uses taller rows and the last roles remain in the scrollable page.
2. Choose a model, then a supported reasoning level. Keyboard focus moves
   from Model to Reasoning effort. Save belongs to this row and becomes
   available on an edit. The disabled default uses a darker teal than the
   active action in the drawing. On a phone the title and labels stack.
   Save remains beside the reasoning level at 320 pixels. The heading and
   separate border make the compact row recognizable at the 14 widths per
   theme flagged for manual review.
3. Save a Telegram change and reload. The integration fixture verified
   persistence, unavailable choices and separate drafts for the two save
   actions. Repository override correctly omits the installation setting.
   No live setting was changed. The fixture did not contact external models.

![Global Telegram model and reasoning selectors](design-qa/telegram-agent/01-telegram-agent-dark-1487.png)

Both formal runs, `formal-web-ui-mxtny976-4251ebc8` and
`formal-web-ui-mxtnx5fp-19d356de`, passed for source
`a19d7a81d1341c53df124108d000219921acdf484b5e65fdbecc67b36ab41518`.
The 72 initial and full-page screenshot pairs passed manual review.
The corresponding manual receipt hashes are
`8fe55f16b48da37ee02fce38c446787c1553b053a43902189fdd90548b093393` and
`506cd4f67247aee0da4ff6bd984c966b14f041a21706ad477039edef819f4497`.
The privacy masks hide native values in those captures. A separate
Chromium visit to the shared Console used candidate assets and synthetic
API responses to check the actual labels and keyboard order. The first
fixture exposed only one model, so the selector was disabled as designed.
A second selectable model allowed the full keyboard check. The audit
found no P0, P1 or P2 issues. The small vertical spacing difference is P3.

final result: passed

## All servers on Health • 2026-12-19

Product Design audit `audit-health-servers-20261219-1` and Coordinator
decision `n7a8a9df0592ae12e` cover option 1, **Compare by server**.
The confirmed source is `s5a60964dcd84e69d` from batch `k2f98438073769f56`,
available through `design.sketch.image`. The original dark 1487 × 1058
image has SHA-256
`6d16a6f4263978382da8c557cba2f94405483f20ca3af21826cc1514ced908d8`.
The matching render has SHA-256
`14ffe897bbd63a51d938237d1a778aa1e8275e81fbea0980991e8d5ec1f98cfd`.

1. Open Health. The collapsed incident strip sits above the comparison.
   Both source and render show the same five machines, states, queue counts
   and disk readings. The status text accompanies the colored dots. The
   offline Windows machine shows its last contact and dashes for live
   readings. The table starts six pixels higher and has the Console's
   usual 1320-pixel maximum width. At 320 pixels the labelled metrics
   stack inside each server row. The Servers link remains reachable.
2. Refresh, open an incident and change the viewport. The incident keeps
   its selected action. Background readings preserve an open attribution
   panel and its keyboard focus. Earlier review caught different timestamps
   for the local row and local capacity. The current view reads one host
   sample for both. The chart retains its own historic measurements and
   scale. Local capacity and 24-hour trends sit side by side below the
   fleet as in the selected option.
3. Check storage and the repository list. The local controls remain
   separate from the remote readings. The viewer test prevents exposure of
   administrator-only hosts. The shared Console preview used candidate
   assets and synthetic data for this matched capture. A second read-only
   visit compared the rendered names with all six live registrations.

![Five servers and the local capacity and trend panels](design-qa/health-servers/01-health-servers-dark-1487.png)

Both full formal runs, `formal-web-ui-mxtov1aj-c98a904f` and
`formal-web-ui-mxtoumq6-0b5ff230`, passed for source
`b4ea2fbf149d4b6865946b44a86ae774d515a0467ff75a5dc8ee807a3be11ff9`.
Earlier attempts exceeding the rendering limit remain diagnostic only.
The complete rerun measured at most 256 ms against an 800 ms limit.
All 36 viewport and full-page screenshot pairs passed manual review.
The manual receipt hashes are
`30d16e130387a6d561441e4b7f51f2fd5b99f85b1763f996dd97c9d881824504` and
`f748065333431402c0fd43a8c0e989417a263980d7e1ca873597a0b18878b3f7`.
The audit found no P0, P1 or P2 issues. The slightly narrower table and
extra historic scale labels are P3 differences.

final result: passed

# Repository and worktree selector review — 2026-12-23

final result: passed

## Findings

The installed selector passed the first side-by-side review. No P0 blockers,
P1 major findings, P2 mismatches or P3 follow-up items remain for this flow.
The selected worktree persists across the four views. A repository report
stays separate from an individual worktree's measurements.

## Reference and scope

Review `worktree-review-f261-01` covers REQ-CONSOLE-09, decisions 241 and 562
and the selected first option in batch `k8006a5589b85e19a`.
The current selection resolved to `s42e651f38004ebad` before capture.
The reviewed source is `f261de00cd960c8f72e2baa2293996325cb87ada`.
The selected image shows the signed-in Tests view with Atlas API expanded and main
checked. The source measures 1495 × 1052 pixels. I compared it at its declared
1280 × 900 CSS viewport with a fresh 1280 × 900 Chromium capture at device scale
factor 1. I used the authenticated Console assets with an isolated Atlas response
for matching text and content. I also used the deployed service and real project
in a separate read-only session.

The following paths are relative to the retained review evidence. The
private report includes each accepted screenshot inline. Screen captures and
site details stay outside Git.

- Reference `header-menu.png` with SHA-256 `e3fb2d226696ddcc2ecf63f35cf7e8c1b573361dce88f0c199986765d0c6173e`
- Implementation `qa-atlas-1/02-approved.png` with SHA-256 `4f6ee6ded3ae19d609f32a7e8ffd264c624a702dc4d77d73cd5556eb11d19aaa`
- Paired captures in `qa-compare/worktree-review-f261-01/` use the reference on the left.
  I inspected `full.png` for composition, `context.png` for the project rail
  and heading, and `menu.png` for typography, hierarchy, icons and focus.
  The `pairs.json` digest is
  `7e53d1b0b643b6e8286db6d248e0b162a54042bb9bc3f15786fa1a7fdb952afa`.

## Checked steps

1. **Check the current worktree** passed. The heading pairs Atlas with Atlas API /
    main. The active project and Tests tab use a bar, weight and color. The branch
    icon and chevron separate scope from the adjacent edit button. The fixture keeps
    the check result visible without running a job.
    `qa-atlas-1/01-tests.png`
2. **Open the menu** passed. The open menu follows the selected design. Search
    receives a visible focus ring, the current row has a check and a Primary badge,
    and the next repository stays collapsed. The menu aligns with its button and keeps
    the Tests status in view.
    `qa-atlas-1/02-approved.png`
3. **Search by branch** passed. Typing “export” narrows the expanded repository to
    fix/export. The header still identifies main until the user chooses a result. The
    field retains focus and exposes its clear control.
    `qa-atlas-1/03-find.png`
4. **Recover from no matches** passed. The plain message “No matching worktrees.”
    stays with the current group. The query remains editable. All worktrees and the
    other repository are still reachable, so recovery needs no page reload.
    `qa-atlas-1/04-empty.png`
5. **Expand another repository** passed. Each repository has a separate All
    worktrees choice. The second Primary badge names web-main without taking the
    active check from main. The divider, indentation and disclosure arrows make the
    two groups easy to tell apart.
    `qa-atlas-1/05-second.png`
6. **Read Usage with no measurements** passed. Main remains selected. The
    unmeasured token and price fields show dashes while the known request count is
    zero. Text below the chart explains the missing measurements. The signed-in
    comparison separately checked measured totals.
    `qa-scope-1/01-usage.png`
7. **Check the Performance scope** passed. A short notice under the heading
    explains that Performance covers the whole repository. It names All worktrees
    exactly as it appears in the menu. The screen withholds broader metrics while main
    is selected.
    `qa-scope-1/02-performance.png`
8. **Return to repository totals** passed. Choosing All worktrees updates the
    heading and restores the reporting controls, totals, charts and activity table.
    Period labels and numeric values accompany color. These figures come from the
    disposable scenario.
    `qa-scope-1/03-restored.png`
9. **Use search on the signed-in Console** passed. The search field scrolls to the
    end of a long query in both sizes. All worktrees remains checked above the
    no-match message. Arrow Down reached the repository and Escape returned focus to
    its button. Protected cards are masked.
    `qa-journey-4/1280-light-empty.png` and `qa-journey-4/390-dark-empty.png`
10. **Select and reload Tests** passed. The main selection, checkmark and Primary
    badge survive reload. A shortened identifier leaves room for the badge even on the
    phone. The browser checked every returned row against the selected repository and
    worktree before and after reload.
    `qa-journey-4/1280-light-tests.png` and `qa-journey-4/390-dark-tests.png`
11. **Follow the selection to Deployments** passed. The button and the checked row
    still agree. The visible set matched the selected owner, which had no deployments
    here. The menu overlays the empty notice until dismissed. The closed-state review
    covers its text.
    `qa-journey-4/1280-light-deployments.png` and `qa-journey-4/390-dark-deployments.png`
12. **Confirm measured Usage** passed. The menu and title still identify the same
    main worktree. The signed-in browser separately compared the token headline with
    its exact response, which excluded unassigned activity. Metrics and other choices
    are masked in these views.
    `qa-journey-4/1280-light-usage.png` and `qa-journey-4/390-dark-usage.png`
13. **Restore Performance on the live site** passed. The menu presents All
    worktrees above the checked branch. The browser confirmed that this choice
    restores the repository report and that the single-worktree view requested no
    whole-repository totals. Steps 7 and 8 show the unmasked equivalent.
    `qa-journey-4/1280-light-performance.png` and `qa-journey-4/390-dark-performance.png`

## Visual and accessibility review

### Type and wording

The heading uses Inter at 28 px, weight 650, line height 37.8 px and −0.035 em
tracking. Inter falls back to system UI and sans serif. The menu uses 15 px text
at 21 px leading. The 13 px semibold Primary badge fits beside the branch. The
smaller labels look sharper than the resampled source. The wording, hierarchy,
line breaks and truncation remain clear.

### Layout

The 193 × 34 px trigger and 340 × 262 px menu share a left edge and a 5 px gap.
The menu has 10 × 12 px padding, a 7 px radius and a soft shadow. Rows have at
least 32 px height. The existing project rail shifts the trigger about 7 px right
of the scaled sketch. The selected row remains in the same position relative to
the field. Keeping the original rail follows decision 562.

### Contrast and focus

The light menu uses dark #202a30 on white. The checked row uses pale #e1f2ef, a
tick and a text badge. Focus follows the active search field. The sketch retained
focus on a background control. Moving it to search supports immediate keyboard
entry. Dark mode kept the check, label and focus ring distinct.

### Icons and imagery

The branch, repository, disclosure, search, file and tick icons retain consistent
line weights and alignment. The installed icon assets and test previews are sharp
with no visible halos or distortion. Dates, screenshots and neighboring project
names vary with the data. The live privacy masks cover unrelated names, results
and amounts.

### Responsive use

The four widths were 390, 760, 1280 and 1487 CSS pixels. At phone width the
heading wraps above the menu and the list scrolls. A long name shortens within its
row. Keyboard selection, Escape, disclosure, clearing and reload worked. Exact
worktree identity remained visible in the selected route.

## Verification history

The earlier release failed its live loading threshold in 38 of 40 views per theme.
The project lookup fix removed that delay. All 80 live and 88 isolated states
passed on this release with a separate manual decision for each. The 80 live
document paint measurements ranged from 180 to 548 ms. The supplemental check
first blocked artifact catalogs, then accepted paged preview reads. Its 50 checks
passed. I replaced one capture taken while the sidebar loaded and repeated the
whole pass with ten sidebar checks. All 60 passed without blocked requests or page
exceptions. The first paired design review required no product change.

- Isolated runs `formal-web-ui-my07e3lf-d3a84170` and
  `formal-web-ui-my07f39k-063bd3a4` covered expansion of a second repository.
- Live runs `formal-web-ui-my0e0xiw-b9ca84df` and
  `formal-web-ui-my0e238f-0b65d9a7` covered the installed Console.
- The signed-in interaction evidence in `qa-journey-4/observed.sha256`
  has digest `97f47f4e90a575c87c937611c3105a2f4457a52952fce42aa177e0a39e3903d5`.

## Open questions and limits

The reference covers the open light desktop menu. I assessed other sizes, dark
mode and other states against the documented behavior. I checked visible focus,
labels, size and contrast, along with real keyboard input. This review does not
certify screen-reader speech, every zoom setting or physical touch accuracy.
Protected content was checked through scoped replies. Sample values in the first
eight steps illustrate the UI.

## Implementation checklist

- [x] Verify the approved trigger, focus, search, empty state and expansion.
- [x] Keep the selected owner through navigation, reload and dismissal.
- [x] Separate missing measurements from zero and whole-repository reports.
- [x] Verify both themes, all four viewport widths and the paired captures.
- [x] Retain the screenshots, decisions and exact release identity.
