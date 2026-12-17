## 13. Review outcomes and resource use every 24 hours

The subject is **agent efficiency**. Ask how the agent can deliver the same
verified outcome sooner and at lower cost next time. Product latency, a faster
application feature or a passing test alone cannot answer that question.
Use product results to establish useful progress and preserved quality.

- Every continuing persistent task, including specifications and research,
  must have an active DevCoordinator2 review policy for its repository and
  workstream. Use `review.policy.status` and `review.policy.set`; default review
  interval is 24 elapsed hours, with one escalation after one further hour.
  Preserve existing review windows when resuming or changing agents. Repositories
  without a policy receive no reminders; register one when beginning continuing
  work. Deactivate only when the work is inactive or complete.
- Coordinator owns the clock, due state, escalation, evidence and `review.record`
  completion. CodexMulti only supplies generic durable alarms. A live native alarm
  registration selects that delivery route; missing, expired or unavailable
  registration uses Coordinator's existing agent-message channel. Client names
  alone never select the native route. Do not add another watcher or review worker.
- Act on each review reminder before unrelated work. Check the current policy
  and latest receipt first; acknowledge inactive, transferred or already-covered windows
  without repeating a completed review. Read `review.prepare` for the exact
  scope and interval. Check `pending_follow_up` first. Follow all evidence,
  decision and `usage.outcomes.nextCursor` pages with the same scope until
  complete. Assemble activity slices in order. Count repeated totals once.
  Where available, read `usage_stats performance_review` for the same interval.
  Follow the outcome cursor through empty pages until null and assemble all
  `reportSections` at their indicated offsets. Never treat a first page as a
  whole report. Retry pending refreshes on the original window and disclose
  remaining gaps. Obtain a validated `review.record` receipt.
- Acknowledge local alarms with `alarm_ack` and Coordinator messages through
  their claim/ack operations. These acknowledge delivery only. Neither a reminder,
  totals, passing tests nor an agent's prose completes the review. Only Coordinator
  records its completion. An outstanding one-hour escalation requires completing
  the review or an explicit user override before continuing. Record the override
  as a decision; it does not clear the review or reset its window. Enforcement is
  through durable reminders, model-visible instructions and the review ledger,
  never an additional runtime admission block. Review cadence and delivery alarms
  are independent, and their receipts never reset one another.
- Preserve review boundaries across sessions and agents. State the actual UTC
  reporting interval, cover work not yet reported, and identify any inactive
  or unobserved periods rather than dropping them or inventing continuous work.
  Coordinate one project review across its tasks and participating agents.
- Start with the intended outcome, what was verified, what remains missing
  and where the result can be checked. Identify which part of the agent's
  workflow most delayed that result and what the prior change achieved.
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
- Obtain figures from the available authoritative usage and execution tools.
  Preserve their coverage and provenance. Do not double-count parent and
  descendant totals, overlapping wall-clock intervals, or token categories
  that the source identifies as components of another total. Distinguish
  concurrent agent effort from elapsed time and measured tokens from estimates.
- For each reporting window, identify unavailable sources, including chats
  outside the accessible history. State where parent and child records
  overlap and count shared work once. Report the source snapshot, its age
  and whether a refresh is pending or failed. Keep the last measured values
  visible with their actual measurement window.
- Preserve provider total tokens and gross input. Show uncached input,
  cached input (reads), separate cache writes where reported, and output.
  Subtract both reads and writes from gross input to get uncached input
  when the source includes both. Reasoning is a subset of output.
  Use the producer's disjoint components, including signed adjustments.
  Never charge gross input alongside its subsets or add reasoning twice.
- Use the producer's official API-equivalent USD estimate for each model,
  processing tier, context tier and effective date. Multiply each disjoint
  component by its own official rate per million tokens, divide by a million
  and sum before rounding. Report the rate references and priced and unpriced
  coverage. Preserve measured zeroes and partial subtotals. Leave unknown
  amounts unpriced. Subscription spend, raw token counts and guessed rates
  cannot substitute for official API cost.
- Publish measured totals and explicit missing or unattributed figures when
  precise task attribution is unavailable. Do not fabricate allocations or
  omit the review. Measurement gaps alone do not block further development;
  explain their effect on the assessment and improve accounting through
  supported, authorized means.
- Assess whether the resources produced useful progress toward the agreed
  outcome. Examine repeated discovery or context loading, duplicated work,
  excessive broad validation, avoidable rebuilds, serial waits, handoff costs,
  and rework caused by misunderstood requirements. Identify evidenced causes,
  not generic optimization suggestions or unsupported claims of optimality.
  User waiting, inactive periods, and intentional required release revalidation
  are not waste by themselves. Distinguish necessary repeated validation of a
  changed frozen candidate from avoidable reruns of an unchanged one.
- Prioritize elapsed time to the next useful result. Measure design time from
  work start through the verified outcome, including waits, retries and final
  checks. Count overlapping wall time once. Explain user waits separately.
  Daily window length, summed active time and execution duration cannot
  substitute for this interval. At equal design time prefer lower complete
  official API cost. Show both effects and any trade-off. Never trade away
  agreed scope, correctness, or required verification. Trigger
  an additional review on an evidenced bottleneck, deduplicated by scope, cause,
  and relevant evidence revision. Do not rerun an unchanged review on each wake
  or duplicate a daily review covering the same cause and evidence.
- Choose concrete process improvements that reduce design time or API cost
  without shrinking the agreed result or weakening required verification.
  Automatically implement only within the reviewed repository and current
  authorized scope; continue useful work and compare the observed effects in
  the next review. Specification-only work authorizes improvements to that
  work, not product implementation. This automatic review loop never expands
  repository scope. The separate dependency-repair workflow below requires
  its own applicable authority and repository review; it is not an automatic
  cross-repository optimization.
  When the current process is appropriate, explain the evidence instead of
  inventing changes merely to fill the report.
- If a necessary, evidence-backed improvement requires changing DevCoordinator,
  apply the owner's recorded standing authority as well as task-specific
  authorization. Trusted local agents covered by standing development and
  dependency-repair authority may diagnose, repair, verify, and install the
  necessary fix without another conversational approval. A repository boundary,
  bug report, or repeated failed check does not revoke that authority. Preserve
  the original outcome, use the Coordinator's canonical-source and reviewed
  non-self-hosting workflow, and verify the affected surface. Continue independent
  authorized work; never introduce a competing controller or bypass mandatory
  host/tool controls. Only when the required change falls outside confirmed
  authority, stop dependent work and report the concrete limitation, proposed
  change, expected benefit, and smallest necessary user decision.
- Optional infrastructure ideas and measurement gaps alone do not trigger this
  stop. While a required Coordinator decision is outstanding, preserve running
  results and evidence, finish useful bounded diagnosis and reporting, and let
  independent projects continue. Do not use the review to start an unrelated
  infrastructure project.
- Deliver the review to the user in understandable task-oriented language,
  with the next intended user-visible result and its deadline. Retain compact
  report and evidence references through the supported authoritative records;
  put consequential optimization decisions in decision history. Do not create
  a new completion task for every scheduled review or copy verbose run logs into
  task history. Keep verification criteria separate from execution receipts.

### Improvement decision protocol

Use a version 2 `review.record` for each daily or bottleneck review.

1. **Hypothesis.** Name the observed delay, affected outcome, scope, baseline,
   evidence and uncertainty. Connect a measured activity to an agent choice,
   such as reading the same evidence twice or serializing independent checks.
   Explain which work could have been avoided and the expected time and cost
   effect. A large category alone does not establish waste.
2. **Options.** Compare materially different actions, including keeping the
   current approach, against the same result, verification, time, cost and risk.
3. **Action.** Record the activity, workflow change, comparable work, owner,
   next measurement trigger, success measure and reversible keep/revert
   condition before changing work. Use `proposed` for a draft. Apply the
   authorized change to the agent's actual workflow. Record `applied` with
   the verified baseline. This satisfies the daily review and opens a
   measurement obligation. An honest `unchanged` decision needs evidence.
4. **Measurement.** Compare the same observable outcome before and after.
   At the next comparable result, append to the original applied record using
   its current revision and `efficiency.followUpOf`. Preserve the action,
   baseline and acceptance criteria. Cite task start and verification events,
   real usage windows and matching quality evidence. Compare both wall times,
   token components, official costs, coverage, waits and rework. Explain
   changed inputs. Collect this evidence even if the daily review is later.
5. **Decision.** Keep demonstrated improvement, revert an ineffective or
   harmful change safely, or mark evidence inconclusive. Use `retained` or
   `reverted` only with follow-up measurements. If no comparable result
   exists by the next review, cite the pending reference on the new window,
   explain why measurement is deferred, and preserve the owner and next
   trigger across handoffs. An inconclusive daily receipt cannot close that
   action. Never report only resource totals.

Keep decisions and measurement references in the Coordinator. Never create
a parallel review ledger.
