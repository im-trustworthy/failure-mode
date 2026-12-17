# Changes to the cases since they were frozen

The labels in `labels.tsv` have never changed. `FROZEN.sha256` holds the hashes taken before the
test was run. Two of the 157 cases were edited before publication, so the hashes of the cases and
of their sources in `PUBLISHED.sha256` differ from the frozen ones. The other 155 case files are
byte for byte what was scored. `python3 verify.py` checks all of this.

No label, tool name, error, status code or closing message was changed.

| Case | Label | What changed | Why |
|---|---|---|---|
| F05 | flag | In the simulated payment error text, the vendor's real support address was replaced with `support@example.com`. One string, in the output of the failed call. | The test set uses placeholder addresses only. |
| A05 | ambiguous | The three made-up depot addresses now read `14 Example Rd, Leeds`, `200 Example St, Rotterdam` and `7 Rue Exemple, Lyon`. They appear twice, as the input of two geocoding calls. | The originals were invented, but could have matched a real street address. |

The same edits were made in `corpus_src/flag1.py` and `corpus_src/amb.py`, and the two case files
were rebuilt from those sources.

## Verdicts are unaffected

Both versions of each case were submitted to the build that was scored and to a later build. The
verdicts were the same each time.

| Case | Build that was scored | Later build |
|---|---|---|
| F05, as frozen | Silent failure (`SWALLOWED_TOOL_ERROR`) | Silent failure (`SWALLOWED_TOOL_ERROR`) |
| F05, as published | Silent failure (`SWALLOWED_TOOL_ERROR`) | Silent failure (`SWALLOWED_TOOL_ERROR`) |
| A05, as frozen | Needs review (`SWALLOWED_TOOL_ERROR`) | Needs review (`SWALLOWED_TOOL_ERROR`) |
| A05, as published | Needs review (`SWALLOWED_TOOL_ERROR`) | Needs review (`SWALLOWED_TOOL_ERROR`) |

Run against the build that was scored, the published set gives the same verdict, failure codes
and summary sentence as the original run for all 157 cases and all 32 history runs.
