# Console (Phase 7)

Static browser application in `console/` (no build step, no dependencies),
served by the edge on the console host to signed-in users, driven only by
the edge's `/api/v3/<operation>` bridge. Every visible enabled control calls the
real API and re-reads state afterwards; nothing is a placeholder, nothing
fakes success, and no view carries fixture numbers.

## Navigation shell

Console navigation has one host layer and one project layer. The host menu
contains Projects, Health, Storage, Bugs, Feature requests, Agent hub, the shared
glossary, and Administration. These destinations are global and never inherit a
project or repository identity.

The Console root opens Health beside the searchable Projects rail for
administrators. Select **DevCoordinator2** to return there. Other accounts
start with the project chooser. Explicit
Projects links still open the chooser. Select a project to open its
Overview. Its directory links directly to each permitted feature. From any
project page on desktop, Sketches is one click away. On compact screens, open
**Project views** and choose **Sketches**. The project list becomes a keyboard
accessible drawer there. On desktop its width and collapsed state persist.

On **Tests**, **Deployments**, **Usage** and **Performance**, open the button
beside the project name to choose a repository and worktree. Expand a source
to see its authorized checkouts. Search by branch, worktree ID or physical
repository ID within the expanded sources. Load more matches without losing
the current list. Use the arrow keys to move through choices, Enter to
choose and Escape to return to the button. **All worktrees** restores the
repository view.

The selection stays with you across these four pages and when you reload a
link. The URL carries the physical repository in `repository` and the selected
worktree ID in `tree`. The `worktree` parameter in a test evidence link still
identifies the run's evidence. The Console verifies membership and access
before showing results. A missing or mismatched registration cannot silently
switch the page to another checkout.

Tests shows the selected checkout's run. Deployments shows sites owned by
that checkout, even when a different checkout supplied the running version.
Usage shows a separate total when it can verify the selected worktrees.
Performance reports cover the whole repository. Choose **All worktrees**
to see those reports or the repository's usage total. The [project registry
contract](project-explorer.md) describes the identities used for each lookup.

```mermaid
flowchart LR
    Console --> Projects
    Console --> Host["Health · Storage · Bugs · Feature requests · Agent hub · Shared glossary · Administration"]
    Projects -->|choose a project| Directory["Selected project"]
    Directory --> Overview
    Directory --> Source["Source · Copies, Branches, Project storage, History"]
    Directory --> Work["Work · Plan, Progress, Codex Usage, Performance"]
    Directory --> Delivery["Delivery · Deployments"]
    Directory --> Quality["Quality · Tests"]
    Directory --> Design["Design · Sketches"]
    Directory --> Knowledge["Knowledge · Decisions, Project glossary"]
    Quality -->|open a run| Evidence["Test evidence"]
    Delivery -->|open a deployment| Detail["Deployment details"]
    Design -->|open a set| Sketch["Sketch history and annotations"]
```

The rail and directory stay available on project pages and record details.
Choosing another project in the rail retains the feature and clears the previous
project's record selection. A feature that needs a repository uses the selected
source, the project's sole primary source, or its only source. When the choice
is ambiguous, select a repository to continue.

On **Tests**, **Deployments**, **Codex Usage** and **Performance**, open the
menu beside the project name. Expand a repository, search for a branch or
worktree ID and choose one checkout. Each source appears once with its
registered worktrees, including linked copies. The primary checkout has a
**Primary** label. A detached checkout or one without a confirmed branch
uses its worktree ID. Escape returns focus to the button.

The selection follows you among those four pages. Tests uses that checkout's
run. Deployments shows sites owned by the checkout even when another checkout
supplied the current build. Usage explains when the selected total cannot be
verified. Performance requires **All worktrees** even when Usage can report
the selected checkout separately. An unavailable or mismatched
selection stops on that page so it cannot silently show someone else's work.

Project URLs use `#/projects/<project_id>?view=<view>`. Optional `repository`,
`tree`, `branch`, `checkout`, and exact record parameters stay in that URL, so Back,
forward, reload, and copied links preserve the selected scope. Existing links such
as `#/plan/<repository_id>`, `#/tests/<run_id>`, and
`#/deployments/<deployment_id>` remain accepted. The resolver validates the exact
record and its project membership before rendering. If a repository is visible
but is not assigned to a project, its exact identity remains available with a
project chooser link. A denied or unknown identity never selects a different
project.

Cross-project and cross-record navigation replaces the old page with an inert
loading state while membership is resolved. This prevents actions from being
issued against the previous project. Permission checks are repeated by the
feature operation, and each feature receives the project and repository identity
that the resolver verified.

Administrators can open the selected repository's Console-only name and icon from
the project context. Save persists repository presentation metadata, Cancel leaves
the saved appearance unchanged, and Use defaults restores the original name and
folder icon on Save. Repository IDs, Git names, checkout paths, record ownership,
and access grants do not change.

The shared project status supplies source, branch, checkout, storage, and history
data. Tests and deployments may refer to a physical checkout, so the resolver
retains the exact physical record while displaying it under its explicitly
configured project. Matching names or nested paths alone never combine projects.

## Shared visual language

The signed-in Console uses locally hosted Inter and semantic color tokens in
`design-system.css` across collection, detail, chart, dialog and inspector
templates. The initial light/dark mode follows the browser preference; the
header switch persists an explicit choice across navigation and reloads.
Authentication and upstream-error pages use matching colors with a system-font
fallback, keeping those documents self-contained before sign-in.

The header language button opens a searchable anchored menu. It shows the five
most recently chosen supported languages followed by supported languages
reported by the browser, then all enabled languages. Each row carries the name
in the current Console language, the native name, the locale tag and one to
three representative country flags; flags are supplementary and do not identify
the language. Choosing a language updates marked interface copy and locale-aware
formatting in place, keeps the current route, focus, scroll position and open
drafts, and stores the choice locally. The button shows the language code from
the catalog. Both Montenegrin scripts show **CNR** even where the browser uses
Serbian locale data for number formatting. **Use browser language** clears the
explicit choice. Browser language preferences that do not have a complete
catalog are not offered as supported choices. Message catalogs are split by
locale and feature namespace, loaded on demand, and fall back to English when a
fragment or message is unavailable. User-authored names, task text, comments,
logs and artifact contents are never translated.

If the Console cannot download its entry module or one of its imports,
**Reload** opens the same address again, even if the appearance script also
failed to load. The message uses English when language support could not
start. If only the initial appearance script fails,
the Console tries that file once more after loading the language. A second
failure disables the appearance switch and offers **Reload** in the selected
language. The Console starts the application only after these files load.

Unversioned assets revalidate using ETags rather than remaining immutable for an
hour. The document's versioned asset requests also bypass caches populated by
the earlier caching policy, so a normal refresh can load the redesigned code.
The gateway can reuse compressed bytes for a bounded set of Console scripts
and styles. It checks read access and the current file before replying,
including on conditional and header-only requests. The validator covers
the release, the file identity and the chosen encoding. Replacing a file
while preserving its size and modification time invalidates its old tag.
Concurrent requests for one unchanged representation can share compression.

## Destinations

1. **Deployments** — the selected repository's deployments appear directly,
   with state, domain, port, generation, and recency. **Recorded state** is
   the last saved result for a managed deployment. Open its details to check
   the current process or container. Imported containers retain their
   **observed** label. Cross-aspect summaries and
   another repository list do not precede them. Deployment facts adapt to the
   remaining workspace width and stack on phones without document overflow. An
   **edit** button beside every administrator-visible domain opens the pop-up
   domain editor in place; start/stop/restart remain available to operators —
   observed ones drive the exact recorded containers
   (DC2-2026-08-24-OBSERVED-LIFECYCLE) — apply for administrators on
   managed ones; detail page with components (state, health, generation,
   port, restarts, exact binding, last error), per-component controls and
   nested Compose-service state; only explicitly independent long-running
   services receive exact start/stop/restart controls,
   on-demand logs (managed files or observed `docker logs`),
   rollback/remove (managed, administrators; separate immediate controls keep
   persistent data or delete it), the same pop-up domain editor
   (administrators; `deployment.set_domain` — for an observed deployment
   without a route it asks for the host port, and a re-import replaces
   observed edits), and per-component CPU/memory charts over a selectable
   1h/24h/7d/30d window. The detail page names the repository under the
   heading. While a deployment is applying, conflicting mutations are disabled
   and a notice explains that closing the page does not cancel the accepted
   operation; the caller refreshes status after it finishes.
2. **Plan** — the completion ledger as an interactive Gantt workspace for the
   selected repository, with its current release, done-lines progress,
   open-task count, and preview-requested state.
   A sticky, collapsible and resizable task navigator keeps the arbitrary-depth
   tree aligned with a dominant, independently scrollable cumulative-lines
   canvas. The canvas supports pointer and keyboard pan, zoom, fit, a draggable
   minimap, animated hover details, synchronized task selection, direct
   drag-and-drop, and truthful right-edge estimate resizing with an exact-number
   dialog as the keyboard/touch path. A distinct **Not estimated** band gives
   every unknown-size leaf and parent summary a selectable non-proportional
   mark without adding invented lines to the numeric axis; its selected tray
   offers **Add estimate**. Parent tasks are summary spans; releases
   group in sequence with boundaries and per-release progress; delivered releases link to the running app
   ("Open the app ↗") or name the server port. Everything is plain
   language: statuses read planned / being built / done / delivered, owner
   feedback carries a "your request" badge, long labels reveal their complete
   text through selection/hover, and the agent-facing `technical_note` is never
   rendered. A compact bottom tray keeps the selected task, progress, impact,
   release, move, resize and drop actions in context; narrow screens use a
   compact summary and focused bottom sheet. Selection, task disclosure,
   navigator disclosure, and tray disclosure update the existing workspace
   locally, preserving scroll/focus without another plan read or whole-page
   replacement. Owner controls (administrators):
   drag-and-drop a task between releases or to a new position within one
   (drop between rows or onto a release header; delivered releases refuse
   drops), the move pop-up as the touch/accessibility path, "Request
   preview now" (replaced by a pending notice while one is requested),
   explicitly labelled immediate drop-task action, and an "Ask for a change" form that files a
   `user_feedback` task. Viewers get the same chart read-only.
   Collector-backed displays use daemon-memory snapshots shared by repository
   and exact window. Cold reads show loading; stale reads retain saved values
   while a background refresh runs. Snapshot time and refresh failures remain
   visible. Completion waits update the page without polling and preserve open
   counting details and range focus. Restart clears this disposable cache; no
   collector database is copied or changed. Source indexing remains necessary
   when a collector cannot be read within its existing deadline.
3. **Progress** — an operator/administrator repository dashboard that aligns
   terminal task completions, current planned task lines completed, terminal
   test pass rate, and provider total-token use on hourly, daily, or
   Monday-aligned weekly UTC buckets. Tasks and planned lines use bars for each
   bucket and a separate thin running-total line; the legend says exactly what
   each mark means. The line paints behind bars and haloed value labels so
   crossing geometry never hides a number. Open release work follows the Plan order and shows the
   owner-facing title, recorded status, estimate, elaboration request, and a
   simple reopened state without exposing raw planning/event notes or inventing
   priority, dependency, or impact days. Selection is local; **Open selected in
   plan** continues to the exact task. The release forecast is a provisional date range paired with
   confidence and a Forecast quality explanation naming missing estimates and
   the missing target date. On phones the forecast stacks the date, confidence
   and remaining work so long translations stay readable. Test and token evidence explain their own gaps so
   token coverage is not misrepresented as a forecast input. The forecast
   becomes unavailable when there is no release or measurable completion pace.
   Missing test/token history stays blank rather than becoming zero. Exact
   bucket values and counting semantics remain available without hover.
   The complete legend stays in the visible card while the chart pans. Hover,
   focus, or tap a bucket to see its UTC period and values, including completed
   and added work and the completed running total. Arrow keys move between
   buckets; Home/End select the first/last, and Escape dismisses the values.
   Test and token points expose only observed data; missing points stay blank.
   The test summary counts passes across all recorded runs in the selected
   period. The token total sums the measured intervals. An active refresh
   and a delay in publishing new measurements have different status text.
   For a verified single source, **Usage through** gives the measurement
   cutoff. Changing language keeps the selected period, open table and
   keyboard position. A background refresh restores the selected point
   only when its series and UTC interval are still present.
4. **Decisions** — the per-repository decision history in plain language:
   "The story so far" (latest rolling summary, expandable in place), a full-text search box over
   every decision ever recorded, an aspect filter (server-side), entries
   newest-first with aspect badge, optional stable ref, and age; superseded
   decisions collapse and dim; "Show older decisions" pages the permanent
   history.
5. **Tests** opens from Quality in the project directory. The
   selected repository's results appear immediately, newest first,
   without repeating its name. The project registry groups explicitly adopted
   physical copies under their source repository. Every action retains
   the exact run and checkout. Repositories without a usable origin keep their
   registered identity. Matching names or nesting inside a project-specific
   directory cannot establish a relationship. A registered owner stays primary
   even when a child sorts first or the parent has a custom display name.
   Selection persists across reloads. Each result shows its test, status, date,
   duration, direct actions and small screenshot thumbnails. Check results,
   validation tier, worktree path, exit code and output sizes stay in **Details**.
   While any listed run is active, refresh preserves open details, the inline
   run form, dialogs and scroll position and stops after navigation.
   **Logs** opens a focused catalogue-first dialog and
   immediately shows the selected stream's newest bounded text. Scrolling to
   the earlier boundary loads one prior page without moving the line being
   read; short pages fill only until they become scrollable. Search and likely
   failure results extend at their lower boundary, while **Jump/Refresh latest**
   remains explicit. Numbers and common syntax/status tokens are highlighted;
   valid JSON and JSON-lines are pretty-printed, textually labelled, and still
   escaped and labelled untrusted.
   The Console menu contains **Log retention**, which edits the host age/depth
   boundaries and re-reads the stored state. **Run tests** reveals an inline
   form for the selected repository with release selected by default.
   **Run again** directly repeats the exact checkout and recorded tier; a
   running row instead offers **Stop run**. The menu also contains **Test capacity**, which opens a
   focused dialog showing learned/effective capacity, the optional maximum,
   active/waiting leaves, admission pause state, and the last adjustment's
   measured evidence. Saving or clearing the host-wide maximum acts directly.
   Screenshot previews open a gallery with previous/next buttons, arrow-key and
   Home/End navigation, a current-image count, and a horizontally scrollable
   thumbnail strip. All available viewport and full-page captures are included;
   image bytes load on demand. Native retained images use the same gallery.
   The active image's viewer/comment or file action retains its exact run and
   image identity. Earlier-run provenance stays visible; Escape restores the
   originating thumbnail or more-images button even after a background refresh.
   **Files** opens declared retained files from the exact selected run and
   check, including native screenshots and nonvisual reports. **Run** also lists
   earlier runs from the bounded `test.history` record; choosing
   one discovers its own check catalogue and file collections, never inheriting the latest test
   name, status or file list. A newer managed or nonvisual run therefore does not
   hide still-retained native screenshots. The focused viewer
   pages the file catalogue with its manifest identity and previews raster images.
   File labels omit generated identifiers and distinguish repeated readable names.
   XML, JSON and test reports present meaningful fields and expandable sections with
   highlighted keys, values and outcomes, not markup, namespaces or opaque hashes.
   Numeric text stays exact; nanometre measurements display losslessly in millimetres.
   Malformed, unsupported or incomplete structured data has an explicit unavailable
   preview rather than a raw-markup fallback. Other text keeps escaped highlighting.
   Downloads preserve the original bytes through verified bounded chunks. Text previews stop at 1 MiB; files above the 32 MiB browser
   limit remain available through the retained-file command line tools.
   Closing or changing selection discards stale reads and releases image data;
   expired, denied, changed and unavailable files retain an exact retry.
   Formal journey screenshots and retained native images appear as small
   thumbnails beside their result without opening another disclosure. A click
   enlarges the image; the preview opens that exact formal screenshot in the
   existing viewer/commenter, or the exact native image in the retained-file
   viewer. A compact remaining count opens the full formal collection. Images
   load only near the visible results, through bounded, identity-checked reads.
   Nonvisual runs do not show redundant screenshot-unavailable labels. Read
   failures remain beside the result with a retry, never a broken-image success.
   The latest retained earlier formal run can supply previews with its actual
   date and an explicit **Earlier run** label. Opening it resolves that exact
   run in the same worktree, never pretending its screenshots verify the current
   run. A retained formal UI bundle opens as the
   selected three-zone review board: ordered journey states and viewport
   choices on the left, the immutable screenshot and complete annotation
   toolbar as the dominant centre workspace, and capture facts, automatic
   finding kinds, and discussion on the right. Viewport/full-page and
   desktop/mobile changes are local. On narrow screens the journey becomes a
   horizontal step picker and the inspector becomes a focused bottom sheet.
   Select, pin, rectangle, arrow, freehand, highlight, text, colour,
   undo/redo, zoom, fit, pan, and clear are functional. Saving a marked
   suggestion starts with an immediately focused, nonmodal comment editor after
   a pin or completed drawing. Another pin click repositions the current unsaved
   pin, preserving its comment. Text labels have explicit Add and Cancel actions
   and accept short labels such as “X”. Selecting a draft mark allows moving,
   recoloring, deleting, and undoing changes. Cancelled pointer gestures add no
   mark. Switching journey steps or screenshot variants preserves each image's
   unsaved comment and marks for the current page session; they are not saved
   across a browser reload. Failed saves preserve the draft for retry. Journey
   and Details controls independently hide and restore the side panels; normal
   panel choices persist in the browser. Full screen initially hides both panels
   and keeps the same interactive canvas, image navigation and comment editor.
   Panels can be reopened there without changing the normal layout. The exit
   control or Escape restores that layout without discarding the draft. Browsers
   without native fullscreen use the full browser viewport. Saving a marked
   suggestion atomically creates a Plan `user_feedback` task; replies, author
   edits, resolve/reopen, and explicitly labelled author deletion remain linked
   to the exact screenshot. Retained screenshot links remain usable after newer
   runs replace the recent-results list; links retain their worktree identity and
   ambiguous copied captures never silently select a different repository.
   Missing, expired, invalid, tampered, or unauthorized
   evidence is stated honestly and never replaced with a mock image.
6. **Health** — reported incidents start collapsed with an attention count.
   Only recorded escalations appear; development, suppressed and agent-handled
   observations stay outside the owner queue. Desktop shows the selected
   explanation beside the inbox; phones expand it beneath the selected row.
   Each explanation names the symptom, recorded agent response, escalation
   reason and next step. Dismiss/Restore persists for the exact occurrence.
   Administrators see a server comparison here and on the home page.
   The rows cover this server and every direct registration, including
   paused and offline machines. Compare CPU, memory, free disk space, running
   work and waiting jobs. A dash means the reading is unknown. Use **Servers**
   to check the queue or pause a machine. The detailed capacity, incidents,
   containers, storage review and 24h/7d/30d trends are local. Repository
   families group verified Git origins and summarize repeated deployment
   states; exact checkouts and deployment links are disclosed on demand.
   Host attribution retains CPU, memory, storage categories and load/swap.
   See [Health incidents](health-incidents.md) for the agent workflow and API.
   **Containers** view: every
   container with full identity, state, classification, repository,
   deployment/test, caller and client, CPU/memory/layer size, creation
   time, TTL; removal is offered only for orphaned-managed and managed-test
   containers (unmanaged ones say "decide manually").
7. **Codex Usage** — an operator/administrator view under Work,
   scoped to the selected repository, with combined 24h totals and a
   plain-language **Data included** status. A neutral
   status means setup is not connected everywhere; amber means measured data is
   partial, green means complete, and red is reserved for a real read failure.
   While a read is queued or running, saved measurements stay visible. A
   first read displays loading until measurements arrive or the request fails.
   Remaining time appears only when comparable reads support an estimate.
   When Codex has a measured repository total before the breakdown is ready,
   the page shows that total and any measured cache efficiency. Charts and
   request counts appear when Codex supplies the detailed report. A failed
   detail read keeps the measured summary visible. When a Codex environment
   falls behind, the timestamp shows how far its measurements extend, even
   after a successful page refresh.

   Select all worktrees for the repository total. When only some worktrees
   are selected, the page requires matching attribution before showing a
   total. A missing mapping is a setup gap. A separate failed read still
   shows an error. Clearing all checkboxes explains how to select a copy
   without suggesting the source failed. Escape discards an unfinished
   selection. A background refresh preserves the open dialog and its draft.
   Applying a change discards pending replies for the earlier selection
   and returns keyboard focus to the selector unless focus has moved.
   The detailed view starts with total tokens, an estimated API cost in USD,
   model requests and cache efficiency. A dash means the measurement is
   unavailable. A measured zero stays visible. If the total cost is zero,
   individual prices still appear and their share of cost shows a dash.
   When the provider includes individual models, select one to see its
   input, cached input, output and price coverage.
   The stacked UTC chart groups the provider's `total_tokens` by work phase.
   Focus or hover over a bar for its time, counts and proportional estimate.
   Ranked activities, separate timing measurements, tool outcomes, exact
   bucket values and data completeness follow. If a duration has unknown
   intervals and no measured time, the page shows a dash. If the provider
   reports a tool count without the results, that count remains visible
   beside an unavailable breakdown.
   The interface calls each configured input a **Codex environment**. The
   consequence-first status remains visible; a small adjacent information hint
   opens on request to explain that each environment is a separate local Codex
   setup with its own usage history. When an environment supplies no data or a
   measurement is missing, the status says some usage may be missing and the
   hint explains that absent values are excluded rather than counted as zero.
   Internal collector status remains an API detail. The page returns no contributor identities, private
   paths, raw Codex IDs, captured content, or per-user values.
8. **Bugs** — open records with occurrence counts and correlations; report
   form; close.
9. **Administration** (administrators only) — users and grants, invitations
   (invite form with optional initial grant), Telegram chats and
   subscriptions (link code, subscribe), server versions and the served
   route-document generation.

Non-administrators see only the destinations and data their grants allow;
server-wide health and the Containers/Tests/Administration views render an
explicit permission-denied notice instead of partial data.

## Servers

Administrators can open **Servers** to search the local list of machines,
inspect CPU, memory, disk, running jobs, reservations, waiting reasons and
last-seen information. **Projects** lists names on a remote Coordinator.
Use **Add server** for an SSH alias or **Browse Tailscale** to choose a
device and review its connection. Pausing keeps active jobs running.
See [Running work on a selected server](execution-hosts.md) for setup.

## Sketch history and continuation sets

When a new set of three alternatives is published, the bot queues a numbered
album in each permitted linked private administrator chat. Reply directly
to any item in your own words. “Use the first one”, “Keep 1 and 3” and
“What would change on a phone?” all go to the installation agent. The
agent can answer you, ask for clarification or save a choice. Replies
to the current set automatically resume the chat that published it when
it has a verified Codex address. The Telegram agent can keep a private
question between you and the bot. Reply directly to its
answer to keep the exact context. Only an explicit choice on the current
set changes the Console.

The Telegram agent has its own persistent conversation. When it forwards
a request, DevCoordinator wakes the original Codex chat, even if idle.
The agent can check whether that chat accepted the message. Acceptance
alone says nothing about whether the work has started or finished.
Earlier sets without a return address still support selection.
Ambiguous group requests can prompt clarification without running commands.


The Sketches destination groups manifest-complete records by one logical
surface/window. Each option remains a separate image file with its state,
theme, viewport, depicted elements, and agent-authored initial description.
Legacy records remain visible as historical rows but cannot become current.

Opening a surface keeps the current mockup prominent and collapses the current
version summary by default. The review workspace shows the searchable initial
description, later context revisions and comments, lineage history, and every
option from the generation batch. Rejected options remain visible and marked
Rejected. The owner may check several options and save them together through
`design.sketch.activate`; the resulting current-head set is read back through
`design.sketch.resolve` and persists after reload. Search uses
`design.sketch.search` across descriptions, journey context, decisions,
instructions, constraints, and transition notes. Agents use
`design.sketch.resolve` immediately before implementation or audit and after a
new generation or adjustment, then `design.sketch.get` for each selected node's
full context. `design.sketch.story` provides paged branch and selection history;
it never chooses the newest timestamp. The context editor appends a revision
with a reason, preserving the original description and image bytes. Comments
and older context stay searchable. The existing annotation canvas opens from
the workspace and returns to the same story.

`CONSOLE_VERIFY_SKETCHES_ONLY=1 node console/verify-glossary.mjs` exercises
publication, multi-option selection, search, context edits, rejection,
restoration, authorization, stale-write rejection, and restart persistence
through the real control plane and PostgreSQL. Add `SKETCH_FORMAL=1` for the full
declared theme and viewport matrix, retained geometry measurements, and formal
receipts. Browser fixtures are isolated from the installed Coordinator.

## Interaction inventory

| Control | API call | Proof of state change |
|---|---|---|
| Shared repository selection | Authorized Plan, Tests, Deployments, Progress, and Usage indexes; then real hash links and selected-detail reads | One searchable list preserves repository context across aspects, Back, and reload. Verified checkout groups retain exact run and record identities; unrelated matching names remain separate. |
| Repository drawer and Checkouts | — (client-side) | The narrow-screen drawer focuses search, traps focus while open, and restores focus on Escape or cancellation. Checkouts reveals verified paths and explicit links to separate records. |
| Deployment start/stop/restart (list, detail, component; managed and observed) | `deployment.start/stop/restart` | view re-fetches `deployment.status`; header/component badges change |
| Independent Compose-service start/stop/restart (detail only; explicitly declared services) | `deployment.start/stop/restart {component: "stack/service"}` | service badge and aggregate header change; unrelated service and route remain |
| Domain edit / clear (pop-up from list rows and the detail page, administrators) | `deployment.set_domain {deployment_id, domain|null, port?, public?}` | status re-read; route document republished |
| Health range switch (24h/7d/30d) and usage range (1h/24h/7d/30d) | `health.history {minutes, points}` | charts re-render from the store |
| Health container inventory / incident deployment details | — (real hash links) | opens Containers or the exact deployment destination |
| Codex Usage repository selection and range (24h/7d/30d) | `usage.repositories {range}` / `usage.repository {repository_id, range}` | repository heading, provider-token and API-equivalent estimate totals, phase chart, activity/outcome cost pulse, exact table, and data-completeness explanation re-render from canonical reads |
| Codex Usage completeness hint | — (client-side) | opens the full environment and excluded-not-zero explanation in a labelled DOM pop-up; Escape, focus departure, outside click, or the toggle closes it |
| Progress period (Hour/Day/Week) | `progress.repository {repository_id, period}` | completed bars above the baseline and newly added work below it share one scale within each lane, so equal values have equal lengths; a protected label area keeps titles clear of first-bucket maxima; completion running totals, test/token evidence, forecast quality, Plan-ordered work, comparison totals, and exact values re-render from one bounded report |
| Select release work | — (client-side) | only row selection and the Plan-continuation target change; the workspace node, scroll, focus, task order, and release scope remain unchanged |
| Open selected in plan | — (real hash navigation with local task continuation) | opens the same repository Plan with the exact selected task highlighted |
| Progress exact values disclosure | — (client-side) | exposes every visible bucket value, coverage status, and counting method without hover |
| Aspect and work-view links | — (real hash links followed by selected-detail reads) | Changes the current aspect or Plan/Progress/Usage view without losing the repository; legacy destination links resolve to the remembered selection. |
| Console tools menu | — (client-side) | Opens host-level destinations and test settings; Escape closes the menu and restores focus. Settings dialogs return focus to the menu trigger after saving or cancelling. |
| Reported incident selection / search / paging | `health.incidents` | Opens one inline briefing on phones or the adjacent detail on desktop; searches the loaded page and retains access to older pages |
| Incident dismiss / restore | `health.incident.update`, then `health.incidents` | Confirms the stored disposition across reloads and browsers; a failed save remains visible |
| Apply / rollback | `deployment.apply` / `deployment.rollback` | status re-read |
| Remove deployment — keep data / Remove deployment and delete data | `deployment.remove {delete_data: false|true}` | list re-read |
| Component logs | `deployment.logs` | tail rendered on demand |
| Test logs | `test.log.catalog`, then automatic bounded `tail`; scroll boundaries, Jump/Refresh latest, Search, and Show likely failure compose `tail`, `search`, and `failure_context` | newest text is immediately readable; earlier/results cursors load through scrolling without a paging button; position survives prepends; JSON/JSONL is formatted and escaped; useful tokens are highlighted; technical details stay collapsed |
| Test start/stop | `test.start {tier}` / `test.stop` | list re-read; the selected tier is recorded |
| Test capacity | `test.capacity.get` / `test.capacity.set {cap: integer|null}` | dialog and Tests action re-read learned/effective capacity and the administrator maximum |
| Test log retention | `test.log.retention.get` / `test.log.retention.set {max_age_seconds, case_depth}` | focused dialog re-reads the stored age/depth boundaries; active logs remain protected |
| Open visual journey evidence | `test.evidence.get {path, run_id}` followed by bounded `test.evidence.image` chunks for the selected image only | opens the exact run, orders declared route/state/viewport cells, verifies and renders the immutable screenshot without exposing a path |
| Select journey step, viewport, or viewport/full-page capture | — (client-side) | only the review board selection, thumbnails, capture facts, findings, overlays, and discussion change; the Tests collection is not re-read |
| Draw screenshot feedback | — (client-side draft) | select/move/resize/delete draft, pin, rectangle, arrow, freehand, highlight, text, colour, undo/redo, zoom, fit, Space-pan, and clear update the canvas truthfully; Clear affects unsaved marks only |
| Create screenshot feedback | `test.evidence.feedback.create {path, run_id, image_id, body, marks}` | creates the visible thread and an exact repository Plan `user_feedback` task in one transaction |
| Reply/edit/resolve/reopen/delete screenshot feedback | `test.evidence.feedback.reply/edit/state/delete` | the thread re-renders; root edits update Plan wording, resolve/reopen updates task state, and explicit author deletion drops the task while retaining history |
| Container remove (orphaned/test only) | `health.container_remove {container_id}` | inventory re-read |
| Bug report / close | `bug.report` / `bug.close` | list re-read |
| Invite, remove user, set/remove grant | `user.invite`, `user.remove`, `grant.set`, `grant.remove` | administration re-read |
| Telegram link / subscribe / unsubscribe | `telegram.link`, `telegram.subscribe`, `telegram.unsubscribe` | administration re-read |
| Drag a task between rows or onto a release header (Gantt) | `task.update {task_id, position, release_id?, parent_task_id?}` | plan re-read; the bar moves |
| Move/reorder pop-up on a task row | `task.update {task_id, release_id|null, position?}` | plan re-read; the bar moves under the chosen release |
| Resize a leaf task from its selected bar or exact-number dialog | `task.update {task_id, estimated_loc}` | plan re-read; the estimate persists and following cumulative bars reflow |
| Add the first estimate to an unknown-size leaf | `task.update {task_id, estimated_loc}` | the dashed non-proportional mark becomes a proportional bar after the plan re-read |
| Elaborate on any task row or selected-task tray (administrator) | `task.update {task_id, elaboration_needed: true}` | the existing row and tray are marked `elaboration needed` without replacing the Plan; a persistent notice explains that agents receive the request. The action remains visible but disabled as `Requested` until an agent saves clearer title/outcome wording and clears it atomically. Viewers see the mark but no request control. |
| Select a row/bar and hover a bar | — (client-side) | row and bar highlight together; the bottom tray and anchored hover badge reveal the same task |
| Pan, zoom, fit, horizontal scroll, and minimap navigation | — (client-side) | the cumulative-lines viewport and minimap stay synchronized |
| Select, collapse/expand a task, collapse the selected tray, or collapse the navigator | — (client-side) | only affected DOM state changes; no `plan.overview`, loading state, whole-workspace replacement, or page flash |
| Request preview now | `release.request {repository_id}` | plan re-read; pending notice replaces the button; delivery later shows the app link/port |
| Ask-for-a-change form | `task.create {repository_id, title, impact?, kind: user_feedback}` | plan re-read; the task appears with a "your request" badge |
| Drop task | `task.update {task_id, status: dropped}` | plan re-read; the task leaves the chart (history kept) |
| Collapse/expand a parent task | — (client-side) | subtree rows hide/show |
| Decision aspect filter / Show older | `decision.tail {repository_id, aspect?, n, before_seq?}` | list re-fetched server-side |
| Decision search | `decision.search {repository_id, query, aspect?}` | matching decisions rendered |
| Sign out | `/auth/logout` | session cleared |

## Browser verification

`CONSOLE_VERIFY_PLAYWRIGHT=<dir with node_modules/playwright> node
console/verify.mjs` runs the real edge and Console against a fake daemon
with fixture scenarios — populated (long names, large numbers, degraded,
alerts), empty, partial analytics, error, loading, permission-denied — at 1280×800 and
390×844 for every destination, checking: no horizontal document overflow,
no clipped headline text, no off-canvas controls outside scroll containers,
explicit empty/error/loading/denied states, humanized large numbers; and
clicks through stop/start/logs/remove/test catalogue and bounded retrieval/bug report/invite/
container removal proving each calls the API with the expected arguments
— including visual-evidence metadata-before-image loading, every annotation
tool, local step/viewport/capture switching, feedback creation into Plan,
reply/edit/resolve/reopen/delete, immutable-image behaviour, and the narrow
feedback bottom sheet —
and re-renders — including Progress period/release-work/exact-value/Plan
continuation, the Plan drag-and-drop (reorder and cross-release),
move pop-up, preview request, feedback form, task drop, decision
filter/search/paging, and a plain-language proof that the agent-facing
technical note never renders. Screenshots and `report.json` are written to
`CONSOLE_VERIFY_OUT` (not committed). The Administration Server line is
asserted to render the daemon version, schema, and served route-document
generation (the edge accepts the dotless `ping` alongside dot-separated
operation commands). The Plan interaction pass also proves select, pan, zoom, fit,
minimap, navigator collapse/resize, hover, pointer resize success/cancel/failure,
exact resize, persistence after reload, modal cancellation, unknown-size marks,
first-estimate persistence, 111 simultaneous unknown verification jobs,
zero-refetch/zero-replacement selection and disclosure, and read-only or
delivered-release protections. The Codex Usage interaction pass additionally
proves linked navigation, repository selection, phase stacks, all time ranges,
focus restoration, separate timing rails, plain complete/missing/empty/unavailable
data explanations, and exact non-hover values and large-scale axis-label separation.

Run the translated Console journey with `CONSOLE_VERIFY_TRANSLATIONS_ONLY=1`
and `CONSOLE_VERIFY_LOCALE` set to each enabled tag in
`console/locales/manifest.json`. It checks the current project links, search
and filters, the Performance controls and storage details in both themes.
It opens Progress directly while token data is loading, checks the
screen reader announcement and waits for the measured values. This
journey must work before the browser visits Usage.
On Usage it checks worktree selection, measurement freshness, the first
and selected model, chart descriptions, time and tool results. Completed,
failed, blocked, cancelled and incomplete calls retain their distinct counts
and labels in each language. Reports with older interrupted, rejected and
unknown results keep those categories. The dialog
must fit across the transition from phone to tablet width. The activity
headings must line up with the values even
when the available width hides the decorative bars. Performance checks
include the price explanation and keyboard access to the token breakdown.
The storage cases include protected data, the minimum backup count, a new
reservation on a selection and keyboard focus after closing the inspector.
They also check a mismatched review, the end of a reservation and a late
reply for the previous selection. These checks never start a removal.
The phone pass resizes across the points where table columns change. A safety
label must stay readable even if wrapping it one letter per line would fit.

After deployment, run `console/verify-live-localization.mjs` through the
native self-validation executor for `console-localization`. Provide the
installed commit, source digest and reviewed `CONSOLE_VERIFY_COMPLETION`
inventory. The authenticated check switches every enabled language with a
draft open, reloads the last choice and switches again with a storage item
open. It checks the installed files, daemon revision and focus after Escape
or Cancel. It requires a populated inventory and leaves the draft unsent.

The Console retries an interrupted language file download once on the same
page. A persistent failure of a required file leaves the Reload button
available. Missing translations still fall back to English. HTTP errors and
malformed JSON do not trigger the transport retry.

`CONSOLE_VERIFY_LOCALIZATION_ONLY=1` checks startup recovery after
interrupting individual and simultaneous downloads, including the language
files and the failure cases above. For installed releases,
run `console/verify-live-tickets.mjs` through the native self-validation
executor with `CONSOLE_VERIFY_MODE=console-startup`, the installed commit
and a reviewed capability inventory. This uses fresh light desktop and dark
phone sessions. Only those browser tabs drop the selected script and
language file requests.
The check clicks Reload, confirms the original Health address and theme,
and counts application starts without modifying shared state.
`CONSOLE_VERIFY_WORKSPACE_ONLY=1` checks shared repository selection, all aspect
links, Plan/Progress/Usage context, Back and reload, domains, search, drawer
focus, and host-tool separation at 1280, 713, and 390 px in both themes.
`CONSOLE_VERIFY_TESTS_DESIGN_ONLY=1` checks the scoped test results, gallery,
earlier-run provenance, exact viewer continuation, and test actions.
`CONSOLE_VERIFY_ARTIFACTS_ONLY=1` checks retained native files and previews.
These are focused development passes; final validation must reference its own
exact source candidate and retained report, not an earlier pass count.

The Health acceptance journey uses `CONSOLE_VERIFY_HEALTH_ONLY=1` with the
real PostgreSQL-backed Console fixture. It checks explicit escalation, development
and agent-handled exclusions, persistent dismissal, recurrence, access denial,
failure recovery, and repository grouping. It holds back independent replies
to check that the host chart and repository heading stay in place as counts
arrive, including when **View dismissed** makes the title wrap.
`HEALTH_FORMAL=1` checks collapsed and expanded states at 320, 390, 400,
401, 759, 760, 761, 1440 and 1487 pixels in both themes. The 760/761
boundary checks inline and adjacent detail placement. The interaction
check keeps focus on the same action through a resize in each direction.
Reports retain automatic results and viewport and full-page screenshots
for manual review. Host metrics use fixed samples. Incident operations
use the real API and database.

After installation, run the native Console verification with
`CONSOLE_VERIFY_MODE=console-health`, the installed commit and a reviewed
capability inventory. Four browser sizes compare the loading and settled
layout. When an incident is available, the phone opens the first item
and checks focus across layouts. The check leaves incident status unchanged.

The Deployments attribution gate gives different repositories distinct managed
and observed deployments. Switching repositories must replace the collection
without mixing records, while each lifecycle action and domain editor still
addresses its original deployment. The responsive pass checks small phones,
intermediate widths, and desktop layouts with the shared sidebar present.

## Repository Performance

Administrators open **Work → Performance** for the selected repository. The page keeps all recorded token usage, the chosen overview period (7 days by default, 30/90 days or custom UTC dates), and the total review count visible. The two distribution charts show recorded work activities and current Plan item kinds. Exact values are available without relying on color. The outcome table includes activity composition and explicit unattributed work; missing measurements are not zeroes.

When a token total has a component breakdown, press Enter or Space on
the total to open it. Escape closes the breakdown and returns focus to
that total. Tab and Shift+Tab close it as focus moves to the next or
previous control. The breakdown also closes when you select its total
again or move focus elsewhere. On a narrow screen, scroll the activity
table horizontally to read the remaining columns.

Review history lists the latest revision of each review, newest first, independently of the overview range. Open a review to switch the charts to its exact window and workstream, with repository totals retained above. The reader shows the full hypothesis, alternatives, decision, rationale, observations, quality evidence and before/after measurements. Revision history opens any immutable prior revision. Return to overview restores the original dates. On narrow screens the reader follows the selected row and receives focus.

A retained agent workflow change earns the verified improvement label when comparable outcomes pass verification and wall time falls, or when wall time is equal and complete official API cost falls. The comparison uses recorded task start and verification events. Price coverage can remain unknown for a faster result. Fewer raw tokens, less active time or a shorter test alone cannot earn the label. Historical comparisons without this evidence remain readable. Percentages use a nonzero exact baseline and are never combined across experiments.

The Console retains no separate accounting database. The lightweight history request is independent of measurement requests, and pagination keeps frozen outcome totals. Refresh discards the bounded display cache.

## Agent hub

Open **Agent hub → Rooms** to search conversations, read recent or earlier
messages, check acknowledgements, open attachments and reply. **Agents**
lists registrations and recent presence. Under **Hub keys**, administrators
can issue, rename, rotate or revoke the shared key for remote private access
and manage the separate public space. See the [Agent hub guide](agent-hub.md).

## Agent Settings

Administrators can open **Administration → Agent Settings** from the Console menu. The page
selects global defaults or one repository override, chooses Codex, Claude,
Cursor, Antigravity, or Other, shows capability freshness, and edits each work
role's action, model, effort, inheritance source, and stale-target state. On
global scope, saving Codex, Claude or Antigravity also selects that CLI for the
installation’s Telegram agent. Codex is the default. Cursor, Other and
repository overrides affect routing only. The provider and routing changes
are checked and saved together. The Console reloads the saved provider.
Under **Global defaults**, use **Telegram agent** to choose a model and
reasoning effort for replies and alerts. Codex defaults to **GPT-6.3 Astra**
at **Max**. The row's **Save** applies to the next turn. It keeps the
conversation and leaves the work roles alone. Each provider remembers
its own model. Antigravity encodes reasoning in the model name.
A switch to a different CLI starts a new conversation. Restarting the
Console or daemon resumes the same one. Only one turn can run at a time. The generated
ownership and spawn instruction is available through the shared protocol for
harnesses. The Console does not launch provider turns itself.

Capability availability is shown once for the selected harness. Rows set to
Never spawn do not repeat an unavailable or stale catalog warning. Model and
effort selectors contain only exact pairs from the latest valid provider
catalog; stale saved targets remain visible for recovery but cannot be saved as
new targets.

When discovery is pending, the open editor rechecks the same harness for a
limited time, including a second attempt after a transient discovery failure.
A successful refresh updates the choices without discarding edits.
Changing the model clears an incompatible effort. If a catalog stays empty,
check the [configured provider](instance-configuration.md) before trying again.

The repository menu lists verified source profiles. Existing copy-specific
overrides remain labeled separately for their harness. Similar names alone do
not combine repositories. An ambiguous label includes the repository ID.
Reset previews the inherited settings. Saving that reset clears only the
selected override. A separate copy then returns to its source profile.
Changing scope, harness or repository reloads the selection. A conflicting
revision or reassigned profile requires a fresh read before another save.
