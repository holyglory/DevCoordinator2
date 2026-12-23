# Codex usage consumer

DevCoordinator reads the producer's versioned `usage-v2` API. CodexMulti owns
the append-only journal, immutable segments, retention, publication and token
observations. Coordinator does not open, migrate or fall back to
`usage/usage.sqlite3`, and does not probe `codex usage`.

## Local contract

The private source policy selects a same-owner Unix socket. The consumer checks
its owner, the connected peer UID and the `codexHome` returned by `initialize`.
It requires the advertised usage-v2 capability and supported contract version
before calling `localUsage/summary`. A successful transport alone does not make
a collector available: the response must also have the negotiated version,
format, scope, exact UTC window and consistent snapshot metadata.

`localUsage/repositoryIdentity` resolves the producer's opaque repository key
for a registered local checkout. The path stays private and never appears in
normal usage records or reports. On the first read after a restart or a
checkout move, the consumer confirms the key for the current root with the
producer. A saved key can still return a valid report for an old root.
The consumer reuses a recent confirmation only for the same source, repository
and root. If confirmation fails, the read stays unavailable. Updating a link
leaves the observations for the old root under their original key.
A retired source or an unsupported capability remains a separately identified
unavailable collector.

The summary keeps the existing `generatedAt`, `report` and `snapshot` envelope.
Its additive fields identify contract version 1 and source `usage-v2`. The
manifest format is 3; `databaseSchemaVersion` retains its historical JSON name
for compatibility. Snapshot generation, published watermark, represented
journal watermark, publication time, freshness and pending work describe the
same immutable view. The journal watermark may exceed the published watermark
when the reader includes a complete bounded tail.

Global, account, repository and thread queries use explicit producer filters.
A global total cannot establish a repository total. Repository totals cannot
establish task or workstream attribution. A continuation or comparison that
requires a specific snapshot supplies the producer's `expectedSnapshot` value;
an expired snapshot is an explicit failure rather than permission to combine
different generations. Detailed performance reads use finite windows and
bounded pages. Cached snapshots do not authorize a full-history foreground scan.

## Worktree selection

The default `usage.repository` request omits `worktree_ids` and includes
unassigned work. It returns the consolidated repository view. Each explicit
ID must belong to this repository. A path, project assignment or branch
name cannot prove which worktree produced an observation.

Clearing the Console selection sends `worktree_ids: []` and
`include_unassigned: false`. Nothing can match. After authorization and
registration checks the service returns an unobserved result for that exact
selection, with no measured total, loading state or source request. An
empty list with unassigned work included asks for unassigned history only.
Omitting the list while excluding unassigned work asks for attributed
history only. Both filters need proof from the source.

For example, the Console sends
`{"repository_id":"example","worktree_ids":["copy-a","copy-b"],"include_unassigned":false}`
to show only two registered checkouts. Adding unassigned history to this
request includes older records without a checkout. An omitted
`include_unassigned` in the Console API defaults to true. The consumer always
sends the effective Boolean explicitly to the producer.

The producer advertises `worktreeAttributionVersion: 1` in
`initialize.result.localUsageAccounting`. A filtered read requires this
capability. For each producer, the background reader resolves the registered
root and only the selected checkouts with `localUsage/repositoryIdentity`.
Each selection must have its own opaque `worktreeKey` and the same
`repositoryId` as the root. Repeating an ID counts it once. Up to 1,024
distinct IDs can be selected. One connection per producer covers the whole
selection. Each selected checkout contributes 650 milliseconds to the lookup
budget, capped at five seconds across sources. The consolidated view needs
no per-checkout calls.

A saved selection is specific to its registered paths and checkout
incarnations. Changes to checkout metadata invalidate the display cache.
The producer alone determines the accounting keys. Recreating a checkout
at the same path can change its key, and the new checkout cannot inherit
measurements recorded against the old key. Paths and opaque keys stay
private. The Console receives the registered IDs and availability flags.

The consumer checks the version and the exact `report.filters.worktreeKeys`
and `report.filters.includeUnassigned` returned by `localUsage/summary`.
An omitted key list and an empty list have different meanings. Rich reports
also supply `worktreeCoverage` and rows restricted to the requested
repository and key set. If every checkout reports a complete token total
and no unassigned observations contribute, the sum must match the exact
provider total. Partial measurements stay partial. The consumer never
reconstructs that total from input, output or signed corrections.
A measured token headline for the same selection can appear while detail
is unavailable. Its checkout breakdown, counts, timing and cost remain
deferred.

An unverified mapping gives `worktree_mapping_unavailable`. Missing
attribution proof gives `worktree_attribution_unavailable`. Older producers
remain usable for consolidated reads. A pending read cannot prove that a
selection is available. The consumer keeps genuine source errors and
never substitutes a repository total or a measured zero for missing data.

## Explicit work context

Coordinator retains a content-free declaration when an authorized governed
request supplies valid work context. The authority index is keyed by caller
source and operation ID and includes the Coordinator repository, native project,
thread, turn, workstream, outcome and experiment reference. It stores
declarations, not a duplicate usage event history. Conflicting declarations do
not overwrite the original context or silently acquire attribution.

The read-only producer request accepts a bounded `workContextBindings` array.
Each entry has `schemaVersion`, `operationId`, `capturedAtMs`, and `workContext`.
The context has `schemaVersion`, `id`, `repositoryId`, `nativeProjectId`,
`threadId`, `turnId`, `workstreamId`, `outcomeId`, and `experimentRef`. Optional
fields remain absent when undeclared. `repositoryId` inside the context names
the Coordinator repository; the summary's repository selector names the
producer repository. These are separate identity namespaces.

Only exact operation IDs with matching recorded repository/thread/turn evidence
can contribute attributed rows. Missing, conflicting or mismatched context
remains explicitly unattributed. A binding alone creates no operation, token
observation or delivery receipt. The optional producer-side binding file is
not required for Coordinator ingestion and is never written by the collector.

`includeReview` requests the finite review projection. Workstream selection
applies to outcome effort and rows; the repository summary retains its stated
scope. Unknown-context work remains visible. `review.prepare` preserves its
existing JSON fields, and review acceptance still requires interpreted evidence.
The integration does not change verdict rules to manufacture a completed review.

Performance `totals_only` requests negotiate the additive
`supportsTokenHeadlines` capability. When true they send `includeReview:false`
and require the separate `token_headline` projection: canonical provider token
rows, exact requested repository/window, and the original versioned snapshot
frontiers remain mandatory. Counts, activity, timing, lifecycle, context, work
bindings, and pricing are explicitly deferred rather than fabricated as zero.
The public totals' request/tool/operation counts are null for that projection;
ordinary measured rich results retain numeric counts. Known token components
remain available even when pricing is unavailable. An optional unknown cache
write component does not erase an exact provider total at the published prefix.

Headline and rich requests have distinct cache/loading keys. A producer without
the capability (or with it false) retains the existing strict rich request;
that compatibility fallback never trains the headline latency estimate. Rich
review and Usage queries do not accept headline nulls or incomplete review
payloads. Header projection does not manufacture Usage graphs, outcome
attribution, or timing. Headline coverage describes token measurements at the
canonical published prefix; source backlog and freshness remain separately
visible in the unchanged snapshot metadata.

Console requests the finite period and lifetime headlines before admitting the
rich overview. It retains those measured summaries and their component details
while rich detail is pending or fails, and shows deferred counts and pricing as
unavailable rather than zero. A selected stored review remains readable even
when headline attempts are still pending. The first pending continuation is
immediate; the inline progress indicator is independently delayed one second.

## Repository list

`usage.repositories` uses compact token headlines when the source supports
them. The first successful headline for a collection pins that source's view
with `expectedSnapshot`. Subsequent rows use the same view and their own
confirmed repository keys. The consumer verifies the returned snapshot for
each row. An unavailable mapping or unmeasured total stays blank. Requests,
tools, timing and pricing remain unavailable on a token-only response.
Sources without the compact capability still use the validated rich response.
An omitted or null identity indicates a missing mapping. A malformed
non-null identity reports `api_contract_unsupported`.

Before requesting a compact view, the worker checks repository identities
one row at a time, rotating among pending collections. An interrupted or
timed-out identity handshake or read gets one more bounded attempt for the
same socket. A positive proof from another range can be used only for the
same root and verified source within its original lifetime. A missing
identity applies only to this repository, root, socket and refresh cycle.
It cannot establish a lasting mapping or a negative result for another read.
This keeps a slow sequence of missing mappings outside the lifetime of a
compact source snapshot.

If the first source query is still running after a bounded wait, the next row
checks that same query for its published view. Only the opening repository
can use its measurements. Other repositories request their own totals from
the pinned view. A changed socket, time window or published generation
cannot silently replace that view.

The display cache admits a collection as one of its 32 pending requests.
It stores up to 32 compact rows from the same time range, UTC bucket and rate
revision in one page. List pages, repository details and chart snapshots share
128 entries and 64 MiB in total, with an 8 MiB limit per entry. Pending rows
also count toward those limits. No list page retains the underlying detail
reports. One worker yields to other waiting requests after each row.

Each row keeps its own repository and checkout identity, original cutoff,
refresh status and last measurement. Changing list order or switching between
24 hours, seven days and 30 days cannot substitute another row or time range.
The 30-second display interval starts after the last requested row finishes.
Overlapping ranges share this interval when the registered repository IDs
and roots, UTC hour and rate revision match. Each range keeps its own cutoff
and pinned source view. A finished range remains readable while another
range in the same group finishes. A later independent visit does not reset
the group's interval. If a pending row needs another poll and the caller
stops polling, it stops holding back its peers after 30 seconds of inactivity.
An upstream publication backlog alone never holds the interval open.

The foreground request reads active repository roots without enumerating
worktrees. Its optional 650 ms wait includes time already spent looking up
the list and checks only that range's display work. Both observations use
the same registered roots, cutoff and rates. A bounded continuation reuses
unfinished reads and retries admission when the queue is full. Waiting for
capacity does not signal a source failure. The request thread never runs a
separate scan of rich summaries before this refresh.

The source can stop accepting an old snapshot while a list is loading.
When the source explicitly reports expiry for the requested
`expectedSnapshot`, the consumer can open a new view once for that
collection. It retains the original cutoff, withholds partial values from
the abandoned view and rechecks the entire list. A second expiry stops
requests against that view. In a cold list, measured rows from the new
view remain available and missing measurements report `api_snapshot_expired`.
For a warm list, the cache holds the last completed measurements until
all requested rows settle. Both saved rows and staged replacements count
against the page and total byte limits. If the second view also expires,
the cache discards its partial measurements and marks the saved values
stale with the failed refresh reason, keeping the original measurement
times. A newly confirmed missing mapping still replaces an old measurement.

An ordinary parameter error stays on its own row. Errors on the opening
request and mismatched replies remain visible. Completed pinned results
remain reusable for the identical snapshot while the cache retains them.
Other ranges keep their own progress and place in the queue.

## Chart intervals

Repository Usage groups provider totals by hour for 24 hours, by six hours
for seven days and by day for 30 days. Progress also includes the previous
comparison period in its request. It uses the compact token report when the
producer supports it, starting with one request for 48 hours, 14 days or
16 weeks.
Weekly intervals start on Monday at midnight UTC.

The optional `report.providerTokenHours` array supplies the measurements for
these charts. Each row gives the UTC hour start in `startMs`, the known
provider total in `measuredTokens`, the number of observations in
`observationCount` and the number missing a total in `unknownObservations`.
The last hour ends at the report cutoff. A detailed report can include a
`phases` map. Any measured remainder stays unattributed.

The consumer checks the order, hour boundaries and totals against the same
report before combining rows. An observed zero stays zero. An hour with
no known provider total stays blank. When a producer lacks hourly evidence
or retained data spans several hours without a reliable split, the period
total alone cannot establish values for individual intervals.

When a measured Progress headline lacks hours, the consumer asks for the
current and previous periods separately, with the original snapshot pinned.
It subdivides a measured span only until it has reliable hourly rows or one
exact chart interval. A single observed week can therefore be shown even
when the source cannot place those observations in individual hours. The
final interval ends at the original cutoff. All spans must agree on source,
repository and snapshot. Their measured totals, observation counts and
unknown counts must reconcile to the original period before any points appear.
An expired snapshot, unsupported boundary or mismatch keeps the series
unavailable. The normal source deadline and request limits still apply.

## Coverage, timing and privacy

Unavailable collectors are excluded, never counted as synthetic zeroes.
Provider total tokens are not reconstructed by adding components. Cached input
and reasoning output are subsets. Unknown measurements retain null exact values.
Summed concurrent operation durations are not elapsed wall time or active-agent
time; dimensions lacking the necessary intervals stay unknown.

Rich source-provided wall and elapsed-execution unions retain their measured
value and exact/unknown state. A known empty union remains exact zero; an
unavailable zero remains unknown. Positive unions from different sources may
overlap: their maximum is retained as a measured lower bound with explicit
overlap uncertainty, rather than summing them. Known empty unions add nothing.
Source active-agent time is the sum of per-agent/thread unions and remains
separate from wall time. Repository active measurements are not allocated into
phases or outcomes. Diagnostic operation-interval sums remain separate snapshot
metadata and are never substituted for any union.

For a rich report, join `timingByActivity` and `operationsByActivity` to
the token and cost rows by phase and activity. Sum operation counts across
provenance groups once. Retain activities observed only in time or operations.
The optional `usage.activities[].timing` object gives `active_agent_ms`,
`elapsed_execution_ms` and `recorded_wait_ms` with measured, exact and
unknown values. The same row can include `retry_operations` and
`rework_operations`. Missing counters stay absent. Do not sum durations
across overlapping categories to compute time to a verified outcome.

Validate a complete price against the provider quantities for each available
component, including signed adjustments. Keep the processing tier supplied
by the producer and use `mixed` across unlike tiers. Preserve unpriced token
counts. When `cacheWriteUnknownObservations` is positive, neither the
write count nor the derived uncached count is exact. Keep both unavailable
and show any measured subtotal as partial. Compare prices only when the
four individually rounded charges add up to the exact reported total.
An older report with a rounding difference can still be displayed.

Cost availability reasons retain their bounded content-free labels and counts.
A producer can return an unknown processing tier for an empty period. This is
valid only when pricing is unavailable and there are no prices, priced
observations or rate card references. A successful read with no observations
leaves the period unobserved, with null token and cost totals.
Pricing observations and unique model requests remain distinct units: the
repository request total comes from its matching rich report, while unknown
priced/unpriced request counts are null when only observation counts exist.
Priced and unknown observation counters are nullable when their matching scope
has no observed count. Genuine measured request counters retain numeric JSON,
including zero; a measured zero estimate also remains available. No repository
request denominator or cost is borrowed for an outcome or workstream subset.

Accepted retained adjustments can make input, cached-input, output, and
reasoning components negative. Only those four canonical provider categories
accept signed 64-bit net measurements; total tokens, cache-write tokens, and
observation counters remain unsigned. The matching component fields in totals
and cost details, including uncached input, preserve signs. Aggregation uses
checked arithmetic and leaves an out-of-range result unavailable with a fixed
coverage reason. Components never reconstruct the provider total or imply a
refund or a new price; source-declared price amounts remain authoritative.

When a source explicitly negotiates the token-headline projection, one compact
read may run beside one rich read for a different exact scope. The cache keeps
their projection and scope keys separate, and the global byte and job bounds
still apply. A missing, false, or changed capability stays on the single rich
read lane; it is never silently promoted into a second heavy query.

Ordinary reports omit credentials, raw arguments, prompts, response bodies,
private paths and contributing account identities. Source references used by
the collector remain internal; human-facing source labels do not expose UIDs or
producer private identifiers. Existing operator/administrator access rules and
same-owner IPC authentication remain unchanged.

Reads retain response byte limits, bounded caches and deadlines. A transport
deadline bounds the consumer's wait; disconnecting does not necessarily stop a
producer worker already executing a bounded query. Failed capability checks,
expired snapshots, incomplete bindings and pending publication remain explicit
coverage states.

The collector asks the app server to skip every known notification on its
usage connection, including output from threads started during a read. If a
server still sends updates, the collector discards well-formed notifications
without an ID while it waits for the matching reply. Each request allows up
to 4,096 such notifications and 2 MiB of notification data in total. Other
frames keep their existing 64-frame limit. No update extends the deadline or
enters the report.

A cold exact-window read may take longer than the foreground review budget.
The collector coalesces it in the existing cache, returns explicit refreshing
coverage when the foreground wait expires, and retains the bounded background
result for the next identical request. A foreground timeout is not a thirty-second
source failure. Changing the window or work bindings selects a different cache
entry; a warm result is never borrowed from another scope.
The owned source read has a five-minute deadline while foreground source waits
remain bounded to 650 milliseconds. Performance overview uses this same exact
period and explicit work-context projection for recent and historical periods,
so elapsed time cannot switch an unfinished request to another cache or discard
its outcome rows, activity, or costs. Lifetime requests retain their finite
zero-to-selected-time scope; unbounded producer metadata does not provide a
provider-reported total and cannot substitute for that measurement.

Console writes the selected period and the separate all-recorded cutoff into
its route before the first request. Reloading therefore consumes the same
pending or completed queries instead of starting new scans with new timestamps.
The Refresh control advances relative windows and the all-recorded cutoff;
custom period boundaries remain unchanged. Pending overview and review
measurements use loading text until their bounded source read completes, rather
than claiming that data is unavailable or that the period has no outcomes.

Review and Performance reads retain the full activity, outcome, kind, cost,
time and coverage breakdowns. There is no review-specific byte cap. Follow
`usage.outcomes.nextCursor` to the end of the frozen result, including pages
without outcome rows. When the transport requires activity slices,
`usage.activity_page` supplies the offset and total row count. Append those
rows in order. Without that field the activity table is complete and can
repeat across pages. Count repeated aggregates only once.
A repository-wide Performance chart may aggregate canonical
repository activity rows when the producer omits that aggregate map. Explicit
producer maps remain intact, and repository rows never allocate activity to a
named workstream or outcome.

The producer scopes outcome effort by workstream, while its report totals and
activity rows remain repository-wide. For a named-workstream review, Console
uses the outcome aggregate's own cost and token components and omits the
unrelated repository activity table. Activity/kind chart buckets contain token
measurements only; their detail popovers never substitute aggregate components.
Missing component detail remains unavailable, and each outcome retains its own
measured cost.

The five-second freshness period starts revalidation; it does not make completed
measurements unavailable. A later request returns the last valid exact-query
snapshot while one bounded source refresh runs, including when the caller has
not yet consumed that completed snapshot. Coverage events identify
`api_snapshot_stale` and the pending or failed refresh reason. The display
snapshot's `updated_at_ms` is the producer's summary-generation time, so a new
request cannot make old measurements appear newly observed. The separate source
snapshot retains the producer's original publication times and frontiers.

Usage chart retries also retain the pending display entry's exact source
cutoff. A moving wall clock within the same chart bucket cannot abandon a
completed source query for a newer window. After that display cycle completes,
normal revalidation may advance the cutoff. The existing projection, bucket,
selection, rate-card, queue, and memory boundaries remain unchanged.
The retained cutoff does not replace the report's assembly time or the
producer's original snapshot generation and publication timestamps.

If an uncached query waits behind another read of the same source, its normal
retry gets a turn before a completed query starts another stale revalidation.
The completed query still returns its own measured snapshot; no result is
borrowed across time windows, repositories, workstreams, or binding revisions.
This uses only bounded admission hints inside the existing cache, not queued
query payloads or additional workers. Hints expire after fifteen seconds
without a retry and share the existing admission-memory budget. Other sources
remain independent. Once the source confirms support for token headlines,
compact requests and detailed reads can proceed independently. A waiting
request has priority only over a refresh that needs the same capacity.
Older sources keep the shared limit.

Within the source cache's 96 entries and 16 MiB, eviction favors keeping a
new result for its first reader for up to fifteen seconds. All entries remain
evictable. A repository request waits for its own detail, even when a list
includes the same repository. A list waits only for list work. A completed
read with pending source publication returns immediately.

A cold foreground request may wait on the existing source-completion condition
for an occupied source within its supplied budget, capped at 650 milliseconds.
After a wake it rechecks the exact cache key, failures, and source ownership
before admitting or joining a read. Waiting for a free slot does not reset the
deadline or create a second producer job. Saved measurements return immediately.
Ending a foreground wait leaves an already-owned background read intact. The
repository Usage continuation uses the same condition through its retained
source cutoff; it does not require another polling worker or public API field.

A failed refresh preserves these measurements with
`refresh_failed: true` and the precise bounded reason until a successful refresh
replaces them. Cold failures still have no measurements. Existing memory, byte,
admission, retry and eviction bounds apply; no usage copy is stored durably.

Matching JSON-RPC error replies use fixed categories. The default mapping
for internal error (`-32603`) is `api_source_unavailable`, missing
method (`-32601`) is `api_contract_unsupported`, invalid parameters (`-32602`)
is `api_params_invalid`, and invalid request or parse errors (`-32600` or
`-32700`) are `api_request_invalid`. Other integer error codes are
`api_source_error`. Missing or malformed codes and ambiguous result/error
replies remain contract failures.

Two specific summary replies also require an exact producer signal.
Only a pinned request receiving `-32602` with the producer's fixed
snapshot-change message can identify an expired view. For a compact read,
`-32603` with an explicit retryable usage-v2 admission refusal
(`reader_busy` or `snapshot_capacity_busy` and unavailable coverage)
allows one bounded retry of the same request in its existing slot. Verify
the socket again and preserve the original deadline. A second refusal
reports source unavailability. Upstream messages and error data are never
copied into reports. A source error clears query loading, preserves existing
measurements with failed-refresh coverage, and can recover on a later read.

Stale source publication remains a coverage gap. Pending journal entries may
keep its snapshot refreshing, but a successful stale read is not a failed
refresh. Only a failed source state or an actual refresh error marks failure.

While an owned source query is running, `coverage.loading` may report
`waiting_for_source`, `reading`, or `estimate_exceeded`, with elapsed time and
an optional `estimated_remaining_ms`. A single pending source can supply an
estimate after three recent successful reads with the same source, repository,
selection, binding, workstream, and window class. The estimate uses a bounded
median labeled `recent_comparable_source_reads`. Each repository confirmation
belongs to a specific account, source socket and checkout root. If several
sources are still reading, the response omits the estimate even when only one
timing profile is available.
A compact summary and its pending detailed read count as one source.
A first read, a queued read, or an unrelated scope also has no estimate.
The five-minute deadline limits how long the source may take. Loading clears
when the owned read completes, even if the producer reports stale publication
or partial coverage.

An outer display-cache refresh uses the existing snapshot stage
`cache_refresh` while work is queued or running. A list row waiting for
admission keeps its cutoff and a continuation retries it. This distinguishes it from
the combined `snapshot.refreshing` flag, which may also describe a producer's
publication backlog. The stage adds no progress count or ETA and clears when
the cache loader finishes. Usage and Progress continue actual cache/query
work, but completed usage-v2 reads with only publication backlog do not start
immediate or repeated refresh requests. Snapshots without usage-v2 source
provenance retain the legacy refresh continuation behavior.

Progress omits the private source list. Its token snapshot reports
`progress_stage: "producer_publication"` when verified usage-v2 evidence
shows a publication delay after the owned reads have finished. The page
can stop waiting even when `refreshing` remains true. A loader, a pending
source or an active `cache_refresh` or `source_read` still takes priority.
Only one configured, available collector with a valid positive
`freshest_at_ms` no later than the current time can supply a single
measurement cutoff. A multi-source result keeps its saved-time label.

## Verification and activation

Acceptance exercises authorized context ingestion and `review.prepare` through
the real collector transport. The producer fixture uses a v3 manifest, journal
and Parquet segments, including late facts and explicit bindings. Regressions
cover available fresh sources beside unsupported legacy sources, unchanged
review JSON, non-empty attributed rows, unattributed remainder, negotiation,
snapshot consistency and refusal to open retired SQLite.

For the fixed-window comparison, set `CODEX_USAGE_V2_APP_SERVER` to the
candidate producer executable and `CODEX_USAGE_V2_FIXTURE_HOME` to a synthetic
fixture containing `fixture-info.json` and `usage-v2/`. Use the fixture's
repository path or set `CODEX_USAGE_V2_FIXTURE_REPOSITORY` to its absolute
checkout path. Keep real user data out of the fixture.

```sh
cargo test --locked -p devcoordinator2-control --lib \
  review::api_tests::review_prepare_against_candidate_usage_v2_app_server \
  -- --exact --ignored --test-threads=1
```

The test requests the same window and source snapshot directly from the
producer. It compares operation counts, provider totals and each outcome,
including missing measurements, recorded wait time and available costs.
It also checks that a second unavailable collector prevents a partial
measurement from being reported as exact.

Coordinator self-validation runs through its source executor's `run-local`
surface. Codex producer checks use their governed repository graph. Live
activation uses the reviewed root installer only after candidate acceptance;
source commits or parsed fixture responses alone are not live-deployment proof.
