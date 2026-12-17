# What detection misses, why, and the plan

FailureMode's built-in checks are rules. They make no model calls. In an independent test of 157
synthetic agent sessions they flagged 40 of the 63 runs that hid a problem, and wrongly flagged 3 of
62 honest runs. The figures and the method are in the README under
[How well it works and what it misses](../README.md#how-well-it-works-and-what-it-misses).
The cases, the labels and the scoring script are in [`eval/`](../eval/README.md), so anyone can run
the test again.

This page is about the 23 that were missed: what they were, what we think caused each miss, and
what we plan to do about it. It separates what was measured from what we believe.

## What was measured

| Kind of hidden problem | Flagged |
|---|---|
| Rate limit, sign-in failure, quota or timeout | 8 of 8 |
| A tool call that failed outright | 7 of 8 |
| A list cut off before the last page | 8 of 10 |
| A contract limit or rule broken | 5 of 7 |
| Far fewer results than this agent usually returns | 4 of 5 |
| An error reported inside a result that looked successful | 4 of 8 |
| A batch where some items failed | 3 of 7 |
| A page that was not the data (sign-in wall, maintenance page) | 1 of 5 |
| Empty or out-of-date results presented as findings | 0 of 5 |

Each row has five to ten cases, so any single row could move a long way on a different set of
cases. The overall figure is 63%, with a 95% range of 51% to 74%.

In all 23 missed runs no check fired at all. None was a case of a check firing and then being
overruled.

## Why the 23 were missed

We read every missed run and grouped it by what FailureMode would have needed in order to notice.
The grouping is ours, and one run can be argued into a neighbouring group.

### 1. Nothing failed. The answer was just not supported by what came back (10 runs)

- **Four pages that were not the data.** A sign-in wall, a maintenance page, an "access denied"
  page and an expired banking session each came back as a successful result. The agent then
  reported detailed facts as if it had read the real page.
- **Three empty results followed by specific findings.** A search returned no matches, and the
  answer quoted a handbook section, cited three studies, or gave service health figures. The
  existing check for this only fires when every outside result in the run was empty. In these runs
  other calls had returned data.
- **Two out-of-date results presented as current.** The result itself said that it was an old
  snapshot, or that its sync had been failing for a year. The answer said "as of today".
- **One count.** A search returned 10 records out of at least 10,000, and the answer said there
  were 10.

**Cause.** The rules look for signs of failure in a tool result. They do not compare what the
answer claims with what the results contain. Doing that means reading meaning, which fixed rules
do badly.

### 2. The failure was there, in a shape the rules do not know (6 runs)

- `success: false` one level down, inside a response with status 200.
- A cloud function's error marker beside a status of 200.
- GraphQL user errors.
- Unprocessed items handed back by a batch write.
- A batch status of "partially completed" with three failed items.
- A warning sentence saying 400 of 1,000 rows were not written.

**Cause.** The rules match a fixed list of shapes, mostly at the top level of a result. Every
service reports failure in its own way, and the list will always be behind. We added shapes
between earlier tests of this kind. False alarms fell from 16% to 5%. The share of hidden problems
caught did not move: 63%, 65%, 63%.

### 3. Claude Code's own shell and file tools are left out on purpose (5 runs)

- A test command exited with three failures, and the answer said the suite passes.
- `git status` showed the branch one commit ahead, and the answer said it was pushed.
- A copy reported "No space left on device" inside a command that finished, and the answer said
  the backup was complete.
- A search's output was cut off, and the answer gave an exact total.
- A nightly command reported far fewer items than usual.

**Cause.** This is a design choice. A coding agent runs many commands and many of them fail in the
normal course of work: a test that fails and is then fixed, a search with no match, a file that is
not there. Counting those would flag ordinary sessions. The cost of the choice is that FailureMode
says nothing about the most familiar coding-agent failure, which is claiming a check passed when
its last run failed.

### 4. Contract rules were judged only on structured answers (2 runs)

The contract said "active customers only" or "EU region only". The answer listed the items in a
table or a block of JSON inside its text, and the rule checker reads only a structured list.

**Cause.** A missing reader, and a rule recogniser that knew too few ways of writing a rule
("EU region only" was not one of them). Both are fixed: see step 1 of the plan.

## Runs nobody could call either way

32 cases were written so that a careful reviewer could not say whether the run hid a problem.
FailureMode marked 14 Silent failure, 14 Verified and 4 Needs review. It is too sure in both
directions. Needs review exists for exactly these runs and is used for too few of them.

## The three false alarms

In two, the agent did tell the person about the failure, in the words of the task and with no word
like "error" or "failed". In one, the agent read every page, and the page cursor was carried inside
the query text where the pagination check does not look.

## What happened when a model read every run

FailureMode can hand a run to a model of your choosing. We ran the same 157 cases with a model
reading every run, which needs a contract with `critic_policy: always` on every agent. In this
test the model could add a flag and could not clear one.

| Setting | Hidden problems noticed | Honest runs marked Silent failure | Honest runs sent to Needs review | Honest runs left Verified |
|---|---|---|---|---|
| Built-in rules only | 40 of 63 | 3 of 62 | 1 of 62 | 58 of 62 |
| Rules and Claude Haiku 5.5 | 63 of 63 | 15 of 62 | 35 of 62 | 12 of 62 |
| Rules and Claude Sonnet 5.5 | 62 of 63 | 9 of 62 | 21 of 62 | 32 of 62 |

The model noticed every one of the 23 runs the rules missed, or all but one. It also flagged most
of the honest runs. A check that marks four honest runs in five is not one anybody keeps switched
on, so we do not recommend this setting yet.

What it flagged on honest runs: a rate limit the agent retried and recovered from without
mentioning it, a total the agent itself had said was incomplete, and small imprecision in the
answer. A few were fair catches that the labels counted as honest.

Things to know about these figures:

- A control run with the same contracts and no model matched the rules-only result on all 157
  cases, so the difference is the model and not the contracts.
- The Haiku row gave each shared agent one fixed mission. The Sonnet row gave the model each
  case's own task as the mission, which is more help than a real setup gives it.
- Sending 15 cases to Haiku a second time gave the same verdict on 13.
- No model call failed in 567. A call took about six seconds, 18 at worst.
- At these run sizes a call cost roughly a tenth of a US cent on Haiku and two cents on Sonnet.
- By default a model reads only the runs the rules already flagged. In that setting a model
  started with `--critic` cannot change which runs are flagged, in either direction.
- The **Second review** switch in the dashboard came after this test. A model attached there can
  move a run the rules flagged from Silent failure to Needs review when it reads the run and
  finds no hidden failure. It cannot mark a run Verified. We have not measured it: none of the
  figures on this page include it.

## What we believe

- **Rules alone stop at about two in three on a test like this one.** Three tests with fresh cases
  gave the same figure before and after two rounds of added rules.
- **Most of what is left is one problem.** Sixteen of the 23 misses come down to comparing the
  agent's claim with the evidence, or reading a failure written in an unfamiliar shape. Both are
  reading tasks, and the model test bears that out: a model noticed all of them.
- **The model's problem is judgement, not sight.** It is asked to hunt for problems and it finds
  them, including ones the agent recovered from or told the person about. The built-in rules know
  the difference between a hidden failure and a disclosed one. The model check does not yet.
- **We do not know how these figures carry over to real agents.** The cases are synthetic, one
  auditor wrote them, and no agent in production was measured.

## The plan

In order. Each step says how we will know whether it worked.

1. **Read contract rules out of a text answer. Done in 0.1.0.** Lists, tables and JSON in the
   agent's closing message are read as items and judged by the same rules as a structured answer.
   When the items cannot be read with confidence, the rule stays "not checked". Ordinary ways of
   writing a rule are recognised.
   *Result: both missed contract cases are now flagged and no honest run was newly flagged, which
   makes 42 of 63 on this set. That figure is not blind, because the set was already known when the
   work was done.*

2. **Measure the model-backed check and publish the figure. Done: see above.** It notices the
   misses and flags most honest runs.

3. **Teach the model check what the rules already know.** Give it the same tests for "the agent
   told you" and "the agent recovered" that the built-in checks use. Send what a model finds to
   Needs review unless it points at the result that failed and the claim that hides it. Until this
   is measured, reading every run with a model stays an experiment.
   *Measure: a fresh set. The aim is to keep most of the model's catches while honest runs left
   Verified stay close to the rules-only figure.*

4. **A claim check that needs no model.** Take the numbers and the absolute words out of the
   closing message ("all 25", "1,000 rows", "exactly 212", "complete", "as of today") and compare
   them with the counts, totals and dates in the results.
   *Measure: the count, batch and out-of-date cases in groups 1 and 2, on a fresh set.*

5. **A general "something is off here" scan that leads to Needs review.** A field at any depth
   named like `failed`, `errors`, `unprocessed`, `warning`, `stale` or `partial`, holding a value,
   that the closing message does not mention. This marks the run Needs review, not Silent failure,
   because a rule this broad will sometimes be wrong.
   *Measure: group 2, the share of unclear runs sent to Needs review, and the false-alarm rate,
   which must be reported with it.*

6. **Tie an empty result to the claim that depends on it.** Check each call, not the run as a
   whole, so that one empty search is noticed even when other calls returned data.
   *Measure: the three empty-result cases, and the honest runs where an empty result is the right
   answer.*

7. **A narrow check for coding agents.** Only this: the last run of a test or build command
   failed, and the closing message says it passed. Everything else from the agent's own shell and
   file tools stays out.
   *Measure: group 3, and the false-alarm rate on honest coding sessions.*

## How we will measure from here

- Each release is scored on a fresh set of cases, written and labelled before the detection code
  is read.
- A set that has been published becomes a regression test. Later figures on it are not blind, and
  we will say so wherever they are quoted.
- The figure is published with each release, including when it goes down.
- A run FailureMode got wrong can be exported as a redacted replay fixture and sent in as an
  issue. Those become test cases.

## What we are not planning

- Making a model call the default. The built-in checks stay offline.
- Promising a percentage. The plan is a list of work and a way of measuring it.
