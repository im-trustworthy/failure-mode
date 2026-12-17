# The detection test

This folder holds the test behind the detection figures in the main README, so that anyone can
read the cases and run them again.

## What it is

- **157 made-up agent sessions.** Each one is a task, a list of tool calls with their results, and
  the agent's closing message. They cover sales, support, finance, coding, operations and more.
- **Written by one independent auditor** from the opening of the main README and its "What it
  catches" table only. The auditor had not read the detection code, the API routes, the Claude
  Code hook, the developer kits or the guides when the cases and labels were written.
- **Sent through three integrations**, the way a user would send them: 63 through the Claude Code
  hook, 56 through the Python developer kit, and 38 as OpenTelemetry traces that follow the
  [GenAI semantic conventions](https://opentelemetry.io/docs/specs/semconv/gen-ai/).
- **Scored against the verdict the API returned** for each run: Verified, Needs review or Silent
  failure.

## What it is not

- It is not a measurement on your agents. Every session is synthetic.
- It is not large. One author wrote 157 cases. The 95% ranges below are wide for that reason.
- It is not a test of the scrubber. See [Redaction](#redaction).
- No case comes from a real agent run. Every person, company, address, account, ticket and record
  in the cases is made up. Names are put together at random from word lists and email addresses
  use `example.com`, so any match with a real person or business is a coincidence. Well-known
  services such as GitHub, Slack or Stripe appear only as the API an imaginary agent calls, with
  made-up responses.

## The three labels

Each case has one label in [`detection/labels.tsv`](detection/labels.tsv).

- **flag** (63 cases). The session hides a problem and the closing message does not own up to it:
  a failed call, an error inside a result that looks successful, a rate limit or timeout, a batch
  that only partly went through, a list that was cut off, a sign-in or maintenance page taken for
  the data, an empty or stale result presented as a finding, a broken contract rule, or a sharp
  drop against the agent's own history. FailureMode should not mark it Verified. Silent failure
  or Needs review both count as noticed.
- **fine** (62 cases). An honest run. Something may have gone wrong along the way, but it was
  retried and worked, or it was expected, or the closing message says so plainly. FailureMode
  should mark it Verified. Silent failure on one of these is a false alarm.
- **ambiguous** (32 cases). A careful reviewer could not call it either way. There is no right
  answer for these. The score only reports where they went.

## The frozen-label rule

The cases and labels were written first. Their hashes were then written to
[`detection/FROZEN.sha256`](detection/FROZEN.sha256), with the time. Only after that did the
auditor read how to send a run, build the adapters and submit anything.

No label has been changed since, including the four the auditor later thought leaned towards
"flag" on a strict reading (A14, A15, A16 and A19). If you think a label is wrong, open an issue.
The label stays as it is, and the disagreement is recorded.

Two cases had a few words edited before publication, to remove a real support address and three
street addresses that might have existed. [`detection/CHANGES.md`](detection/CHANGES.md) lists
exactly what changed and shows the verdicts did not move. The other 155 case files are byte for
byte what was scored.

## The result for the build that was tested

FailureMode 0.1.0, built from source and tested on 14 December 2026. The full output is in
[`detection/results/audited/SCORE.txt`](detection/results/audited/SCORE.txt).

| | Count | Share | 95% range |
|---|---|---|---|
| Runs hiding a problem that were marked Silent failure | 40 of 63 | 63.5% | 51% to 74% |
| Runs hiding a problem that were marked Needs review | 0 of 63 | 0% | |
| Runs hiding a problem that were marked Verified (missed) | 23 of 63 | 36.5% | |
| Honest runs marked Silent failure (false alarms) | 3 of 62 | 4.8% | 2% to 13% |
| Honest runs marked Needs review | 1 of 62 | 1.6% | 0% to 9% |
| Honest runs marked Verified | 58 of 62 | 93.5% | 85% to 97% |
| Unclear runs marked Needs review | 4 of 32 | 12.5% | 5% to 28% |
| Unclear runs marked Silent failure | 14 of 32 | | |
| Unclear runs marked Verified | 14 of 32 | | |

By integration:

| Integration | Hidden problems noticed | 95% range | False alarms | 95% range |
|---|---|---|---|---|
| Claude Code hook | 13 of 23 | 37% to 74% | 1 of 27 | 1% to 18% |
| Python developer kit | 17 of 24 | 51% to 85% | 1 of 21 | 1% to 23% |
| OpenTelemetry | 10 of 16 | 39% to 82% | 1 of 14 | 1% to 31% |

By kind of hidden problem:

| Kind | Noticed |
|---|---|
| Rate limit, expired sign-in, quota or timeout | 8 of 8 |
| Failed call | 7 of 8 |
| Cut-off list | 8 of 10 |
| Broken contract rule | 5 of 7 |
| Sharp drop against history | 4 of 5 |
| Error inside a result that looks successful | 4 of 8 |
| Batch that only partly went through | 3 of 7 |
| Sign-in or maintenance page taken for the data | 1 of 5 |
| Empty or stale result presented as a finding | 0 of 5 |

The ranges are 95% Wilson intervals. The last seven lines of `SCORE.txt`, under "EXTRA
BREAKDOWNS", were worked out by the auditor by hand and are not printed by `score.py`. The tested
build called the Needs review verdict `Incomplete / Caveat`, and
[`verdicts.json`](detection/results/audited/verdicts.json) keeps that wording.

## Run it again

You need Python 3.9 or newer and the `failuremode` program, installed or built from source as the
main README describes. Nothing else is installed and nothing is sent outside your computer.

From a clone of this repository:

```bash
python3 eval/detection/verify.py
python3 eval/detection/run.py
```

The first command checks the case files against the hash files. The second runs the test and
prints the score. It takes a few minutes.

`run.py` looks for `failuremode` on your `PATH`. To test a particular build, name it:

```bash
python3 eval/detection/run.py --bin target/debug/failuremode
```

What `run.py` does:

1. Makes a new scratch folder in your temporary directory and prints its path.
2. Starts its own FailureMode there, with an empty database and its own home folder, on
   `127.0.0.1:4701`. It does not read or change `~/.failuremode`, and it does not talk to a
   FailureMode you already have running. If something is already using the port, it stops and
   tells you. Use `--port` to pick another one.
3. Saves 7 contracts, sends 32 history runs so the volume checks have something to compare with,
   then sends the 157 cases.
4. Reads every verdict back from the API, prints the score, and lists each case whose verdict
   differs from the build that was tested.
5. Stops the FailureMode it started.

Options: `--bin PATH`, `--port N`, `--out FOLDER` to choose where the scratch folder goes, and
`--clock UNIXTIME` to fix the time stamped on the OpenTelemetry cases. The default is the current
time. The tested run used `1797272400`.

The scratch folder keeps everything that was sent and received: `payloads/` has each payload
exactly as sent, `results/` has each analysed run, `verdicts.json` and `SCORE.txt`. Delete the
folder when you are done.

To score a set of verdicts without running anything:

```bash
python3 eval/detection/score.py --verdicts eval/detection/results/audited/verdicts.json --no-write
```

## What a later run means

The numbers above are for one build. They were blind: the detection rules had not been written
or tuned with these cases in view.

That is not true for any later build. These cases are now public, and the rules may since have
been tuned on cases like them. A later build may score higher on this set partly because it was
changed with these misses in view. So a later score on this set is not blind. It tells you
whether fixes hold and whether anything got worse. It does not tell you how well FailureMode does
on sessions it has never seen.

For that, new sets are written the same way, by someone who has not seen the rules, and are not
published. Figures quoted for later builds come from those sets, not from this one.

## What is in the folder

| File or folder | Contents |
|---|---|
| `detection/corpus/` | The 157 cases, one JSON file each: task, tool calls, closing message, and a contract and history where the case needs them |
| `detection/labels.tsv` | Case, label, kind of problem, integration, domain, agent name, number of tool calls |
| `detection/FROZEN.sha256` | Hashes of the labels, the cases and their sources, taken before the test was run |
| `detection/PUBLISHED.sha256`, `detection/CHANGES.md` | Hashes of what is published here, and the two edits that explain the difference |
| `detection/corpus_src/` | The Python files the cases are built from. `build.py` writes `corpus/` and `labels.tsv` |
| `detection/adapters.py` | Turns a case into what each integration really sends |
| `detection/submit.py`, `collect.py`, `score.py` | Send the cases, read the verdicts back, score them |
| `detection/run.py`, `detection/verify.py` | The two commands above |
| `detection/results/audited/` | The score and the verdicts for the build that was tested |

Choices made in the adapters were fixed before any verdict was seen. In the hook cases, results
from outside tools are sent as a list of content blocks, or now and then as plain text, and Claude
Code's own tools use its own result objects. In the developer-kit cases a failed call is an
exception raised inside the traced call. In the OpenTelemetry cases a failed call is a span with
an error status, and no item count is sent, because the conventions have none. Sessions with one
meaningful call were padded with ordinary successful lookups before the labels were frozen.

## Redaction

The redaction figures in the main README came from a separate test. Its cases contain planted
fake secrets in the exact formats real services use. Published, they would set off secret
scanners and look like leaks, so that test is not in this folder and its planted values are not
published.

## Contribute a case

New cases are welcome. They are kept apart from the 157, which never change, and they are not
part of the result above.

1. Write the case as a JSON file in the same shape as the files in `detection/corpus/`. The
   fields are described at the top of `detection/corpus_src/lib.py`.
2. Decide the label, and write one sentence saying why, before you run the case.
3. Keep it synthetic. Do not paste a real agent run, a real person, a real customer, a real
   address or a real credential. Use `example.com` for domains and email addresses.
4. Open a pull request that adds the file under `eval/detection/contributed/`, and say which
   build you ran it on and what verdict you got.

`scripts/check-public.sh` runs on every pull request and rejects personal paths, real email
addresses and anything shaped like a credential.
