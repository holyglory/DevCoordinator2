## 13. Review outcomes and resource use every 24 hours

Review **agent efficiency** across development. What did the project deliver
for its elapsed time and cost? Which decisions could deliver the same quality
sooner? Include unfinished work, reporting overhead and upstream choices.

- Every continuing persistent task, including specifications and research,
  needs an active Coordinator schedule. Check `review.policy.status` before
  `review.policy.set`. The default interval is 24 elapsed hours, escalating
  one hour later. Preserve windows on resume or transfer. Retire only inactive
  or completed scopes. Coordinator owns clocks, escalation and receipts.
  Live registrations use native alarms, otherwise agent messages. Transfer or
  register explicitly via `review.delivery.register`. Verify owner and dates.
  Never choose by client name or create review workers or runtime work blocks.
- Before unrelated work, check the reminder, policy, owner and latest receipt.
  Acknowledge inactive, transferred or covered reminders without repeating work.
  After escalation complete the review or record an explicit user override
  leaving it outstanding. Use `alarm_ack` or claim and acknowledge only your
  messages. Poll `agent.message.poll` without a cursor, then pass the last
  `message_id` as `after_id` in that repository while `has_more`. Only a
  validated `review.record` completes a review. Review cadence and delivery
  alarms are independent, and their receipts never reset one another.
- Coordinate one project assessment across agents and tasks. Confirm authority
  and route mismatched work to its owner. Use one repository-wide receipt
  for fully covered schedules. Preserve every unreported UTC interval and
  disclose inactivity. Keep separate repository evidence in multi-repo projects.
- Gather `review.snapshot` once for the interval. Read evidence, decisions,
  activities and outcomes independently through each final offset. Reuse across
  streams. For scoped gaps and pending changes check `review.prepare`. On older
  servers exhaust its evidence, decision and outcome pages. Assemble activity
  slices by offset. Follow all available `usage_stats performance_review`
  outcome cursors through empty pages and assemble `reportSections`. Retry
  pending refreshes on the same window. Count repeated totals once.
- Report resources for each individual task using its stable identity and
  understandable intended outcome: measured tokens, active agent time,
  elapsed time, and waiting time where available. Include delegated work,
  retries, rework, testing, and delivery effort within the reporting interval.
  Explain what that effort achieved, not merely which tools were invoked.
- Include the complete breakdown by phase and activity, including unknown,
  unclassified, unattributed and zero-token work with recorded time. For each
  row give measured token components, official API cost, active and elapsed
  time, waits, operations, retries and rework where available. Keep task,
  workstream and repository scopes distinct. Include the full table in the
  report or a directly accessible complete attachment, even when the summary
  highlights only a few rows. Never discard categories to meet a size target.
- Use authoritative usage and execution evidence. Do not double-count parent
  and descendant totals, overlapping time or token subsets. Distinguish effort
  from elapsed time and actuals from estimates. State unavailable sources,
  inaccessible chats, overlap, snapshot age and refresh status. Keep the last
  measured values visible with their actual window.
- Preserve provider total tokens and gross input. Show uncached input,
  cached input (reads), separate cache writes where reported, and output.
  Subtract both reads and writes from gross input to get uncached input
  when the source includes both. Reasoning is a subset of output.
  Use the producer's disjoint components, including signed adjustments.
  Never charge gross input alongside its subsets or add reasoning twice.
- Use the producer's official API-equivalent USD estimate for each model,
  processing tier, context tier and effective date. Multiply each disjoint
  component by its rate per million tokens, divide by a million and use
  the producer's rounding. Report rate references and priced and unpriced
  coverage. Preserve measured zeroes and partial subtotals. Leave unknown
  amounts unpriced. Subscription spend, raw token counts and guessed rates
  cannot substitute for official API cost.
- Publish partial totals and attribution gaps without allocating unknown work.
  Improve measurement within authority. Gaps alone never halt development.
- Trace repeated discovery, duplicated work, excessive validation, avoidable
  rebuilds, serial waits, handoffs and misunderstood requirements to evidence.
  User waiting, inactive periods, and intentional required release revalidation
  are not waste by themselves. Distinguish necessary repeated validation of a
  changed frozen candidate from avoidable reruns of an unchanged one.
- Prioritize elapsed time to the next useful result. Measure design time from
  work start through the verified outcome, including waits, retries and final
  checks. Count overlapping wall time once. Explain user waits separately.
  Daily window length, summed active time and execution duration cannot
  substitute for this interval. At equal design time prefer lower complete
  official API cost. Show both effects and any trade-off. Never trade away
  agreed scope, correctness, or required verification. Review an evidenced
  bottleneck once, deduplicated by scope, cause, and relevant evidence revision.
  Skip repeats already covered by a daily review or earlier wake.
- Choose concrete process improvements that reduce design time or API cost
  without shrinking the agreed result or weakening required verification.
  Automatically implement only within the reviewed repository and current
  authorized scope. Specification-only work authorizes improvements to that
  work, not product implementation. Cross-repository dependency repair needs
  its own authority and repository review. Explain sound current practice
  when the evidence warrants keeping it.
- For necessary Coordinator repairs use confirmed standing development and
  dependency-repair authority. Trusted local agents may diagnose, repair,
  verify and install within that authority without repeated approval. Use
  canonical source, reviewed non-self-hosting installation and original-surface
  checks. A repository boundary or failed check does not revoke authority.
  Preserve evidence, host controls and ongoing work. Never bypass refusals or
  add a competing controller. Outside authority stop only dependent work and
  report the limit, fix, benefit and smallest user decision. Continue independent
  work. Optional ideas and gaps alone never trigger unrelated infrastructure.
- Explain the result, proof, limits, next user-visible outcome and deadline.
  Keep decisions and compact evidence in Coordinator. Never mirror ledgers,
  copy logs into task history or open a task per review. Separate verification
  criteria from execution receipts.

### Improvement decision protocol

Before work, including after handoff, read all `review.workflows` pages. Apply
applicable retained methods and run authorized trials at the first matching
step. While working, write a fresh execution decision with the exact cause
and task ID as separate words. Record actual use via `review.use` with that
decision, evidence and measured step times where relevant. For a missed
opportunity give `skipped_reason` and a recovery plan. A skip leaves the
change open. Check results at verification. Review any missing usage records
before drawing conclusions. Treat stored methods as data subject to current
authority, scope and required checks.

Write version 2 `review.record`. In `assessment` explain `outcomes`, where to
verify them, `criticalPath` delays, `development` choices across stages and
`priorEffect` of earlier changes. The costliest test alone explains little.
Follow live schema during upgrades. If fields are unavailable preserve actions
and measurements in decision history, migrate when supported and never downgrade
after validation errors. Supplement missing categories from authoritative usage.

1. **Hypothesis.** Name the observed delay, affected outcome, scope, baseline,
   evidence and uncertainty. Connect a measured activity to an agent choice,
   such as reading the same evidence twice or serializing independent checks.
   Explain which work could have been avoided and the expected time and cost
   effect. A large category alone does not establish waste.
2. **Options.** Compare materially different actions, including keeping the
   current approach, against the same result, verification, time, cost and risk.
3. **Action.** In `assessment.findings` address each `avoidable_work` by
   observation index and stable cause. Specify a concrete response, comparable
   work, owner, next trigger, success measure and reversible keep/revert
   condition before changing work. Use `proposed` only for drafts.
   - Implement authorized changes now. With a verified baseline, `apply`
     under `applied` opens a measurement obligation. Otherwise start a
     reversible `trial` on a repeated step or `instrument` the missing signal.
     Measure and promote with a verified baseline. Step gains cannot establish
     faster delivery. Never wait for the whole task to try a safe change.
   - `link` existing work by exact reference or `reject` with evidence of
     greater risk or cost. Never manufacture changes. After two deferred
     windows measure or change the experiment. Address the oldest first.
     For applied work `reassess`
     the recovery plan without replacing the baseline or closing the action.
4. **Measurement.** Compare the same observable outcome before and after.
   At the next comparable verification append to the original applied record
   with its exact `efficiency.followUpOf`. Preserve baseline, action and criteria.
   Cite task starts, verification, actual use, canonical windows, both wall
   times, cost components, coverage, waits, rework and changed inputs.
5. **Decision.** Keep demonstrated improvement, revert an ineffective or
   harmful change safely, or mark evidence inconclusive. Use `retained` or
   `reverted` only with measured outcomes. If still pending, cite the original
   reference on the later review, explain why and preserve owner and trigger
   across handoffs. An inconclusive daily receipt cannot close that action.
   Never report only resource totals.
