import type {
  RunCoverage,
  RunDetailResponse,
  RunSummary,
  Tier1Result,
  VerdictStatus,
} from "../types";
import { runLabelKind, type RunLabelKind } from "./verdictLabel";

function isCoverage(value: unknown): value is RunCoverage {
  if (!value || typeof value !== "object") return false;
  const c = value as Partial<RunCoverage>;
  return (
    typeof c.tool_calls === "number" &&
    typeof c.inspected === "number" &&
    typeof c.skipped_workspace === "number" &&
    typeof c.closing_message_captured === "boolean"
  );
}

const CLOSING_NOT_CAPTURED =
  " The agent's closing message was not captured, so what it told you was not checked.";
const NO_TOOL_CALLS = /There were no outside tool results to check: the agent made no tool calls\.$/;
const ALL_WORKSPACE =
  /There were no outside tool results to check: (?:all (\d+) tool calls? were|its (1) tool call was one of) the agent's own workspace tools, such as its shell and file tools\.$/;
const NONE_READABLE =
  /There were no outside tool results to check: FailureMode recorded (\d+) tool calls? and none had an outside result to read\.$/;
const CHECKED =
  / FailureMode checked (\d+) tool results? and found no hidden errors(?: or cut-off results)?(, and the amount of output is in line with earlier runs)?\.(?: (\d+) tool results? said there were more pages, and they were not read\.)?(?: It left out (\d+) tool calls? to the agent's own workspace tools\.)?(?: (\d+) tool calls? came with no result to read\.)?$/;

/**
 * A fallback for a server too old to send coverage figures on the run list. Such a server
 * sends only the sentence it wrote from them, and for a clean run that sentence states
 * every figure, so they are read back out of it here. It returns null for any sentence it
 * does not know.
 */
export function coverageFromSentence(sentence: string): RunCoverage | null {
  let text = sentence.trim();
  const closing = !text.endsWith(CLOSING_NOT_CAPTURED.trim());
  if (!closing) text = text.slice(0, text.length - CLOSING_NOT_CAPTURED.length).trim();
  // These sentences do not say whether the run was compared with earlier ones, so that
  // figure is left out here.
  const base = { closing_message_captured: closing };

  if (NO_TOOL_CALLS.test(text)) {
    return { ...base, tool_calls: 0, inspected: 0, skipped_workspace: 0, without_result: 0 };
  }
  const workspace = ALL_WORKSPACE.exec(text);
  if (workspace) {
    const n = Number(workspace[1] ?? workspace[2]);
    return { ...base, tool_calls: n, inspected: 0, skipped_workspace: n, without_result: 0 };
  }
  const none = NONE_READABLE.exec(text);
  if (none) {
    const n = Number(none[1]);
    return { ...base, tool_calls: n, inspected: 0, skipped_workspace: 0, without_result: n };
  }
  const checked = CHECKED.exec(text);
  if (checked) {
    const inspected = Number(checked[1]);
    const pages = Number(checked[3] ?? 0);
    const skipped = Number(checked[4] ?? 0);
    const empty = Number(checked[5] ?? 0);
    return {
      closing_message_captured: closing,
      volume_baseline_applied: Boolean(checked[2]),
      tool_calls: inspected + skipped + empty,
      inspected,
      skipped_workspace: skipped,
      without_result: empty,
      ...(pages > 0 ? { pages_not_read: pages } : {}),
    };
  }
  return null;
}

/**
 * How much of a run was checked: from its loaded detail, else from the figures on the list
 * row. Only when the row has none (an older server) is the server's sentence on a clean run
 * read instead. Null when it is not known.
 */
export function coverageOf(
  run: RunSummary,
  detail?: RunDetailResponse | null,
): RunCoverage | null {
  const fromDetail = detail?.analyzed.tier1?.coverage;
  if (isCoverage(fromDetail)) return fromDetail;
  if (isCoverage(run.coverage)) return run.coverage;
  if (run.verdict_status === "healthy") return coverageFromSentence(run.operator_what_happened);
  return null;
}

export function labelKindOf(run: RunSummary, detail?: RunDetailResponse | null): RunLabelKind {
  return runLabelKind(run.verdict_status, coverageOf(run, detail));
}

function ownTools(count: number): string {
  return count === 1
    ? "1 was this agent's own file or shell command, which FailureMode does not inspect."
    : `${count} were this agent's own file and shell commands, which FailureMode does not inspect.`;
}

/** One line that says what was checked on a run, in plain words. */
export function coverageLine(coverage: RunCoverage): string {
  const total = coverage.tool_calls;
  const inspected = coverage.inspected;
  const own = coverage.skipped_workspace;
  const tooLarge = coverage.too_large_to_keep ?? 0;
  const unread = Math.max(0, total - inspected - own - tooLarge);
  const parts: string[] = [];
  const tooLargeText =
    tooLarge === 1
      ? "1 result was too large to keep, so it was not checked."
      : `${tooLarge} results were too large to keep, so they were not checked.`;

  if (total === 0) {
    parts.push("The agent called no tools, so there was nothing to check.");
  } else if (inspected === 0 && own >= total) {
    parts.push(
      "Nothing outside the agent's own workspace was called, so there was nothing to check.",
    );
  } else if (inspected === 0 && tooLarge > 0 && unread === 0) {
    parts.push("No outside result was checked.", tooLargeText);
    if (own > 0) parts.push(ownTools(own));
  } else if (inspected === 0) {
    parts.push(
      total === 1
        ? "The 1 tool call had no outside result to read, so nothing was checked."
        : `None of the ${total} tool calls had an outside result to read, so nothing was checked.`,
    );
    if (tooLarge > 0) parts.push(tooLargeText);
    if (own > 0) parts.push(ownTools(own));
  } else {
    if (inspected >= total) {
      parts.push(total === 1 ? "Checked the 1 tool result." : `Checked all ${total} tool results.`);
    } else {
      parts.push(`Checked ${inspected} of ${total} tool results.`);
    }
    if (own > 0) parts.push(ownTools(own));
    if (tooLarge > 0) parts.push(tooLargeText);
    if (unread > 0) parts.push(`${unread} came with no result to read.`);
  }
  if (!coverage.closing_message_captured) parts.push("No closing message was captured.");
  return parts.join(" ");
}

/** Shown on a clean run recorded before coverage was counted. */
export const COVERAGE_NOT_COUNTED =
  "This run was recorded before FailureMode counted what it checked.";

/**
 * The quiet line on a run card. Null when there is nothing true to say yet, and on a clean
 * run with nothing to check: its label and the server's own sentences already say that, with
 * the reason, so the line would only repeat them.
 */
export function cardCoverageLine(
  status: VerdictStatus,
  coverage: RunCoverage | null,
): string | null {
  if (coverage) {
    if (status === "healthy" && coverage.inspected === 0) return null;
    return coverageLine(coverage);
  }
  return status === "healthy" ? COVERAGE_NOT_COUNTED : null;
}

/** Said wherever rules are listed as not checked. */
export const RULES_NOT_CHECKED_HELP =
  "The built-in checker judges a rule only when the answer gives the items and the values the rule needs, as data or as a list or table in the text. A model-backed critic can judge the rest: start FailureMode with --critic anthropic, --critic gemini or --critic openai.";

/** Said instead when FailureMode runs with no model, so no run is sent to one. */
export const RULES_NOT_CHECKED_NO_MODEL =
  "The built-in checker judges a rule only when the answer gives the items and the values the rule needs, as data or as a list or table in the text. No model is set up to read rules like these. To add one, start FailureMode with --critic anthropic, --critic gemini or --critic openai.";

/** Added when this run was not sent to the model, so a model would not have judged it. */
export const RULES_NOT_SENT_TO_MODEL =
  " This run was not sent to that model: by default it reads only runs that the checks on tool calls and results flagged. To have it read every run, set critic_policy to always in the agent's contract. That is one model call per run.";

/** True when the second review names a model, false when it is the built-in check alone,
 * and undefined when this server does not say. */
export function hasModelCritic(provider?: string | null): boolean | undefined {
  if (!provider || !provider.trim()) return undefined;
  return provider
    .split("+")
    .map((part) => part.replace(/:error$/, "").trim())
    .some((part) => part && part !== BUILT_IN_PROVIDER);
}

/**
 * The help under rules that were not checked. With no model set up, it says so. A run the
 * model was not asked about gets the policy clause. When the run's analysis is not loaded
 * yet, that is not known, so the line stays as it is for a flagged run.
 */
export function rulesNotCheckedHelp(tier1?: Tier1Result | null, modelCritic?: boolean): string {
  if (modelCritic === false) return RULES_NOT_CHECKED_NO_MODEL;
  return tier1 && tier1.should_escalate_to_critic === false
    ? RULES_NOT_CHECKED_HELP + RULES_NOT_SENT_TO_MODEL
    : RULES_NOT_CHECKED_HELP;
}

export interface ContractRuleResults {
  failed: string[];
  passed: string[];
  notChecked: string[];
  /** Why each rule in `notChecked` was not checked, by rule, when the run recorded it. */
  reasons: Record<string, string>;
  /** Where the items were read from, when the rules were judged against the answer's own list. */
  itemsRead: string | null;
  /** Where the number of results came from, when it is not a count of listed items. */
  countBasis: string | null;
}

/** A rule that was not checked, with the reason when the run recorded one. */
export function ruleWithReason(rule: string, reasons: Record<string, string>): string {
  const reason = reasons[rule];
  return reason ? `${rule}: ${reason}` : rule;
}

const RULES_MET =
  /Mission rules checked and met: (.+?)\.(?= Mission rules NOT CHECKED: | No historical baseline anomaly detected\.| Statistical baseline '|$)/;

function quotedList(text: string): string[] {
  return text
    .split('"; "')
    .map((rule) => rule.replace(/^"/, "").replace(/"$/, "").trim())
    .filter(Boolean);
}

/** The count limit a finding is about, when it is about the least or greatest number of results. */
function countLimitOf(evidence: unknown): number | null {
  if (typeof evidence !== "object" || evidence === null) return null;
  const record = evidence as Record<string, unknown>;
  const limit =
    record.invariant === "min_output_count"
      ? record.min_output_count
      : record.invariant === "max_output_count"
        ? record.max_output_count
        : null;
  return typeof limit === "number" ? limit : null;
}

/**
 * The contract rules on a run, in three groups: broken, met and not checked. Every run
 * records all three in its coverage figures. A run recorded before broken and met rules
 * were named gives them in the findings and in the built-in checker's note instead.
 */
export function contractRuleResults(detail: RunDetailResponse): ContractRuleResults {
  const { tier1, report } = detail.analyzed;
  const critic = report.engineering.critic ?? detail.analyzed.critic;
  const findings = report.engineering.tier1_findings ?? tier1.findings ?? [];

  // A run records each rule it broke by name. A broken count limit is also a finding,
  // which says how many items there were: it joins the rule that set the limit, so the
  // rule is listed once. On a run recorded before rules were named, the critic's
  // sentence stands in for them.
  const brokenRules = [...(tier1.coverage?.mission_rules_failed ?? [])];
  const limitFindings: string[] = [];
  for (const finding of findings) {
    if (finding.code !== "CONTRACT_INVARIANT_VIOLATION") continue;
    const limit = countLimitOf(finding.evidence);
    const at =
      limit === null
        ? -1
        : brokenRules.findIndex((rule) => new RegExp(`(^|\\D)${limit}(\\D|$)`).test(rule));
    if (at >= 0) {
      brokenRules[at] = `${brokenRules[at]}: ${finding.message}`;
    } else {
      limitFindings.push(finding.message);
    }
  }
  const failed = [...brokenRules, ...limitFindings];
  if (
    brokenRules.length === 0 &&
    critic &&
    critic.failure_codes.includes("SEMANTIC_CONSTRAINT_DRIFT")
  ) {
    failed.push(critic.operator_summary);
  }

  const met =
    critic && critic.provider.startsWith("deterministic_replay")
      ? RULES_MET.exec(critic.engineering_diagnosis)
      : null;

  return {
    failed,
    passed: tier1.coverage?.mission_rules_met ?? (met ? quotedList(met[1]) : []),
    notChecked: tier1.coverage?.mission_rules_not_checked ?? [],
    reasons: tier1.coverage?.mission_rule_reasons ?? {},
    itemsRead: tier1.coverage?.answer_items_read ?? null,
    countBasis: tier1.coverage?.result_count_basis ?? null,
  };
}

/** The internal name of the built-in rule check, as the server reports it. */
const BUILT_IN_PROVIDER = "deterministic_replay";

/** Ordinary names for the model providers a server can be started with. */
const PROVIDER_NAMES: Record<string, string> = {
  anthropic: "Anthropic Claude",
  gemini: "Google Gemini",
  openai: "OpenAI",
  openai_compatible: "an OpenAI-compatible model",
};

/** True when the provider name says the call to the model failed. */
export function criticCallFailed(provider: string): boolean {
  return provider.trim().endsWith(":error");
}

/**
 * The critic provider in plain words. The server names it with internal names, such as
 * `deterministic_replay` or `anthropic+deterministic_replay`, and those stay as they are in
 * the API; only what a person reads changes. A model name is added when one is known.
 */
export function criticProviderLabel(provider: string, model?: string | null): string {
  const parts = provider
    .trim()
    .split("+")
    .map((part) => part.replace(/:error$/, "").trim())
    .filter(Boolean);
  const models = parts.filter((part) => part !== BUILT_IN_PROVIDER);
  if (models.length === 0) return "built-in rule check";
  const names = models.map((part) => {
    const [name, ...rest] = part.split(":");
    const ordinary = PROVIDER_NAMES[name] ?? name.replace(/_/g, " ");
    const detail = rest.join(":").trim();
    return detail ? `${ordinary} (${detail})` : ordinary;
  });
  const shownModel = model?.trim();
  const label = shownModel ? `${names.join(", ")} (${shownModel})` : names.join(", ");
  return parts.includes(BUILT_IN_PROVIDER) ? `${label}, with the built-in rule check` : label;
}

/** "Second review: ..." for wherever the dashboard names the critic. */
export function secondReviewLabel(provider: string, model?: string | null): string {
  return `Second review: ${criticProviderLabel(provider, model)}`;
}

/** From this many unchecked rules on, a card counts them instead of naming each one. */
const MANY_UNCHECKED_RULES = 3;

/**
 * The impact text of a run, with a long list of unchecked rules folded into a count. Runs
 * analysed since the report itself does this arrive already folded. A run stored before
 * that still names every rule with its reason, so the same fold is made here. The text is
 * returned unchanged whenever the stored sentence is not exactly the one expected.
 */
export function foldUncheckedRules(
  impact: string | undefined,
  rules: string[],
  reasons: Record<string, string>,
): string | undefined {
  if (!impact || rules.length < MANY_UNCHECKED_RULES) return impact;
  const opening = impact.match(
    /These mission rules were not checked(?:, because the built-in checker cannot judge them)?: /,
  );
  if (!opening || opening.index === undefined) return impact;
  let at = opening.index + opening[0].length;
  for (let i = 0; i < rules.length; i += 1) {
    const reason = reasons[rules[i]];
    const named = `"${rules[i]}"${reason ? ` (${reason})` : ""}`;
    if (!impact.startsWith(named, at)) return impact;
    at += named.length;
    const separator = i === rules.length - 1 ? "." : "; ";
    if (!impact.startsWith(separator, at)) return impact;
    at += separator.length;
  }
  const count = `${rules.length} mission rules were not checked on this run.`;
  return impact.slice(0, opening.index) + count + impact.slice(at);
}
