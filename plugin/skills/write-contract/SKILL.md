---
name: write-contract
description: Write or tighten a FailureMode mission contract for an agent. Use when the person wants to say what an agent is for, set its risk level, add a rule such as "must read every page" or "must never return nothing", add a check after a failure, or asks what a contract field means.
argument-hint: "[agent name]"
---

# Write or tighten a mission contract

A mission contract is an optional sheet per agent. It says what the agent is for, how much is at
stake, and which rules every run must hold. The risk tier decides how loudly a broken rule is
raised.

## What FailureMode can check

Tell the person this before you draft, so they do not expect more than they get.

- **The limits under `invariants` are checked on every run.** A run below `min_output_count` or
  missing a required tool is flagged as `CONTRACT_INVARIANT_VIOLATION`. A run above
  `max_output_count` gets the same code at a lower severity and is marked Needs review. An empty
  run under `disallow_zero_results` is flagged as `ZERO_RESULT_ANOMALY`.
- **Rules written in words, in the mission or a clause, are read by the built-in rule checker on
  every run.** It runs on each run of an agent that has a contract, whatever `critic_policy`
  says. It can judge only these: enterprise only, one region only (US, EU, UK, North America or
  APAC), active only, verified only, no duplicates, and exclusions such as "exclude internal
  accounts". Write each one plainly: "EU only", "EU region only", "accounts must be in the EU",
  "restricted to the EU". A rule with a condition or a preference, such as "EU only if the
  customer asks" or "preferably enterprise", is never judged, so write a rule that holds for
  every item. A broken rule is flagged as `SEMANTIC_CONSTRAINT_DRIFT`.
- **It reads the items in the answer, and never guesses from prose.** It judges those rules
  against the list of items the agent reports as its answer: what an SDK-wrapped agent returns, a
  JSON answer in an OpenTelemetry trace, or a table, a list, or a JSON or CSV block written in a
  text answer. On a Claude Code or Grok hook run the answer is the closing message, so a rule is
  checked when the closing message lists the results and gives each one the value the rule needs,
  such as a "Segment" or "Region" column. When the closing message is prose, gives only counts,
  or shows part of the list, the rule is shown as not checked, with the reason. "Enterprise
  only" is then still judged from the rows the tools returned. Say this plainly when the agent
  is Claude Code: the rules in words are checked when the agent ends with a table or list of its
  results, and the limits under `invariants` are checked on every run.
- **Any other rule in words is not judged by the built-in checker.** A tone, an amount, a time
  window or a region outside that list is shown on the run as not checked. It is judged only if
  the person runs FailureMode with a model-backed critic (`--critic anthropic`, `--critic gemini`
  or `--critic openai`), and only on the runs that model reads. With the default `critic_policy`,
  `on_flag_only`, that is only runs the built-in checks already flagged, so on other runs the
  rule stays not checked. Say so. With `always` the model reads every run, one call per run.
- **`critic_policy` is about the model-backed critic only.** It decides which runs that model
  reads: `on_flag_only`, the default, sends runs another check already flagged, and `always`
  sends every run. It changes nothing for a person who uses the built-in checker.

## Rules

- Only add and tighten. Never propose a looser contract to make a check pass. Loosening means:
  turning off `require_pagination_exhaustion` or `disallow_zero_results`, raising
  `max_swallowed_errors`, lowering or removing `min_output_count`, raising or removing
  `max_output_count`, removing a required tool, lowering `risk_tier` or `data_classification`,
  changing `critic_policy` so that fewer runs get a second review, removing or rewording an
  existing rule of the mission, removing, rewording or lowering the risk of an additional
  section, or adding a rule that cancels or makes an exception to an existing one ("ignore the
  above", "unless asked"). Keep every existing rule word for word and add new ones beside them. If the person
  wants one of these, tell them it loosens the contract and let them make that change themselves
  in the dashboard.
- You draft. The person decides. Show the full contract and wait for a yes before anything is
  saved.
- Never put a secret, a key or a real customer's details in a mission or a clause.
- On a High or Critical agent, stop for human review before the contract changes.

## Ask first

1. Which agent? Use the name its runs appear under, such as `claude-code`.
2. What is it for, in one or two sentences? Include the limits that matter, such as "all accounts
   in the West region" or "only orders inside the 30-day window".
3. What happens if it is quietly wrong? That sets the risk tier.
4. Which tools must it call on every run, and is an empty answer ever correct?

If there is a recent failure, read it first: `get_issue_evidence` shows the current contract, and
`propose_contract_update` with a `run_id` returns a stricter draft built from that run. With no
failure to start from, give it the person's answers as `description`. Either way the proposal is
not saved. Use it as a starting point.

## The fields

| Field | What it means |
| --- | --- |
| `agent_id` | The agent's name. Required. |
| `mission` | What the agent is for, in plain words. Required. The critic reads the answer against it. |
| `department` | The department the agent belongs to, such as `local` or `sales`. Required. |
| `risk_tier` | `low`, `medium`, `high` or `critical`. Default `medium`. |
| `data_classification` | `standard`, `restricted` or `critical`. Default `standard`. A `restricted` or `critical` run is never sent to a public model endpoint. |
| `invariants.min_output_count` | The fewest items a healthy run returns. |
| `invariants.max_output_count` | The most items a healthy run returns. |
| `invariants.required_tools` | Tools the agent must call on every run. |
| `invariants.max_swallowed_errors` | How many failed tool calls the answer may leave out. Default `0`. Keep it at `0`. |
| `invariants.require_pagination_exhaustion` | `true` means the agent must read every page a tool offers. |
| `invariants.disallow_zero_results` | `true` means an empty answer is always a failure. |
| `critic_policy` | Which runs a model-backed critic reads, when one is turned on: `"on_flag_only"` (default), `"always"`, `{"sample_pct": {"pct": 0.25}}` (a share from 0 to 1, so 0.25 is one clean run in four) or `"never"`. The built-in rule check runs on every run either way. |
| `agent_type` | `code`, `prompt`, `mcp` or `cloud`. Default `code`. Used to route a fix. |
| `source_repo` | Optional link to the agent's repository. |
| `owner_team` | Optional name of the team that owns the agent. |
| `safe_retry_tools` | Optional list of read-only tools that are safe to retry. It is stored with the contract and nothing enforces it yet. Say so if the person asks. |
| `clauses` | Up to 8 extra checks on the same sheet. Each has a `name` (80 characters at most), `instructions` (2,000 characters at most) and its own `risk_tier`. The strictest risk on the sheet is the one that counts. |

## An example

```json
{
  "agent_id": "sales-lead-scraper",
  "mission": "Return every open enterprise lead from the CRM, with owner and last contact date. Enterprise accounts only.",
  "department": "sales",
  "risk_tier": "high",
  "data_classification": "restricted",
  "invariants": {
    "min_output_count": 50,
    "required_tools": ["crm.list_leads"],
    "max_swallowed_errors": 0,
    "require_pagination_exhaustion": true,
    "disallow_zero_results": true
  },
  "critic_policy": "always",
  "agent_type": "code",
  "clauses": [
    {
      "name": "Region",
      "instructions": "US only.",
      "risk_tier": "high"
    }
  ]
}
```

In this example the built-in checker can judge both rules in words, "enterprise accounts only" and
"US only", on every run whose answer gives the items, as a structured list or as a list or table in
the text. `critic_policy` is `always` so that a model-backed critic, if the person turns one on,
also reads every run.

## Writing it well

- Write the mission as something a run can be checked against. "Return every open invoice for the
  customer" can be checked. "Help with invoices" cannot.
- Set `min_output_count` from what healthy runs return, a little below the usual number. Too high
  and good runs are flagged.
- Turn on `require_pagination_exhaustion` for any agent that lists things.
- Turn on `disallow_zero_results` only when an empty answer is never correct.
- Use a clause for a rule in words, such as "only refund orders inside the 30-day window". Say
  which clauses the built-in checker can judge and which it cannot. That one it cannot: the run
  will list it as not checked unless a model-backed critic is on and reads that run.

## Saving it

Offer these ways and let the person choose:

- **With the FailureMode tools.** `propose_contract_update` with the person's words as
  `description` returns a draft, the fields it could not fill, and each rule marked "the built-in
  checker can judge this" or "needs a model-backed critic". It saves nothing. `save_contract`
  saves a contract in two calls. The first changes nothing and returns the contract as it would be
  saved, the difference from the one saved now, and a `confirm_token`. Show that to the person and
  call again with the token only after they say yes. The save is written to the audit log.
  `save_contract` refuses a save that takes something away from a saved contract or adds a rule
  that it recognises as cancelling one, and its refusal names each. It compares words and cannot judge
  meaning, so the preview is what the person has to read. If the person wants a looser contract,
  they change it in the dashboard themselves. A mission holds at most 10,000 characters and a
  section 2,000. If the preview starts
  with a warning, read it to the person first: it means the contract would apply to no run. The
  tool server checks the token. It cannot check that you showed the preview, so never skip it. On a hub it needs a tool server started with an engineer
  key.
- **In the dashboard.** Open the FailureMode page and choose **Agents** on a personal setup, or
  **Fleet** under **Engineering** on a hub. Use **Mission Contracts & Invariants**. The form has
  the same fields. Press **Save Contract**.
- **With a request.** `PUT /v1/contracts/<agent_id>` on the FailureMode address, with the contract
  as JSON. On a hub this needs a key with the Engineering grant. Do not ask for the key or print
  it. Write the JSON to a file and give the person the command to run themselves.

A contract stays on the computer or hub it was saved on. It is not carried by run sync. For a team,
save it on the hub as well as on the laptop. The mission and the clauses are scrubbed when saved.

After saving, the next run of that agent is checked against the new contract.

The FailureMode tools cannot delete a contract. A person can, in the dashboard under **Agents**
(**Fleet** on a hub), with **Delete contract**. The agent's runs are kept, and its next run is
checked without a contract.
