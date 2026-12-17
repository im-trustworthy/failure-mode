import React, { useEffect, useState } from "react";
import {
  getEngineeringReportJson,
  getEngineeringReportMarkdown,
  getRunSlackPayload,
  type SlackBlockKitPayload,
} from "../api";
import type { RunDetailResponse } from "../types";
import {
  contractRuleResults,
  criticCallFailed,
  criticProviderLabel,
  secondReviewLabel,
  COVERAGE_NOT_COUNTED,
  coverageLine,
  rulesNotCheckedHelp,
  ruleWithReason,
} from "../utils/coverage";
import {
  copyToClipboard,
  countOf,
  downloadJsonFile,
  formatConfidence,
  formatDurationMs,
  formatEngineeringDeployment,
  formatExactTimestamp,
  formatRelativeTime,
  plainSize,
  shortenedOf,
  shortenedSentence,
} from "../utils/format";
import { runLink } from "../utils/links";
import { closingExcerpt, plainSteps } from "../utils/plainSteps";
import { runLabelKind, verdictLabel } from "../utils/verdictLabel";
import { feedbackLabel, type Workspace } from "../utils/workspace";
import { BaselineChart } from "./BaselineChart";
import {
  AlertTriangleIcon,
  ChevronDownIcon,
  ChevronRightIcon,
  CopyIcon,
  DownloadIcon,
  FileTextIcon,
  LinkChainIcon,
  ShieldLockIcon,
  SparklesIcon,
} from "./Icons";
import { RedactedJson } from "./RedactedJson";
import { SpanTimeline } from "./SpanTimeline";
import { WhyRulesNotChecked } from "./UncheckedRules";
import { verdictClass, VerdictIcon } from "./VerdictBadge";

/** How many flagged steps the plain-words section spells out before it points at the list. */
const MAX_PLAIN_STEPS = 5;

interface RunDetailInspectorProps {
  detail: RunDetailResponse | null;
  loading: boolean;
  workspace: Workspace;
  onAuthError: (message: string) => void;
  onNotify: (message: string, tone?: "success" | "error" | "info") => void;
  /** Whether FailureMode runs with a model as second review. Undefined when not known. */
  modelCritic?: boolean;
}

export const RunDetailInspector: React.FC<RunDetailInspectorProps> = ({
  detail,
  loading,
  workspace,
  onAuthError,
  onNotify,
  modelCritic,
}) => {
  const [expandedFindings, setExpandedFindings] = useState<Record<number, boolean>>({});
  const [focusedSpanId, setFocusedSpanId] = useState<string | null>(null);
  const [markdownPreview, setMarkdownPreview] = useState<string | null>(null);
  const [showMarkdown, setShowMarkdown] = useState(false);
  const [loadingMarkdown, setLoadingMarkdown] = useState(false);
  const [downloadingJson, setDownloadingJson] = useState(false);
  const [showFinalOutput, setShowFinalOutput] = useState(false);
  const [showSlackPreview, setShowSlackPreview] = useState(false);
  const [slackAudience, setSlackAudience] = useState<"operator" | "engineering">("operator");
  const [slackPayload, setSlackPayload] = useState<SlackBlockKitPayload | null>(null);
  const [loadingSlack, setLoadingSlack] = useState(false);

  const runId = detail?.analyzed.run.id;

  useEffect(() => {
    setExpandedFindings({});
    setFocusedSpanId(null);
    setMarkdownPreview(null);
    setShowMarkdown(false);
    setShowFinalOutput(false);
    setShowSlackPreview(false);
    setSlackPayload(null);
  }, [runId]);

  if (loading && !detail) {
    return (
      <div className="inspector-panel inspector-empty">
        <p>Loading trace analysis…</p>
      </div>
    );
  }

  if (!detail) {
    return (
      <div className="inspector-panel inspector-empty">
        <p>Select a run from the table to inspect failure taxonomy, baseline drift, and redacted spans.</p>
      </div>
    );
  }

  const { analyzed, feedback } = detail;
  const { run, report } = analyzed;
  const eng = report.engineering;
  const critic = eng.critic ?? analyzed.critic;
  const durationMs = Math.max(0, Date.parse(run.ended_at) - Date.parse(run.started_at));
  const coverage = analyzed.tier1?.coverage ?? null;
  const shortened = shortenedOf(analyzed.run.attributes);
  const binaryNotStored = analyzed.report.engineering.redaction_summary.binary_not_stored ?? 0;
  const binaryBytes = analyzed.report.engineering.redaction_summary.binary_bytes_not_stored ?? 0;
  const kind = runLabelKind(report.status, coverage);
  const steps = plainSteps(run, eng.tier1_findings);
  const closing = closingExcerpt(run);
  const showStep = (spanId: string) => {
    setFocusedSpanId(spanId);
    document
      .getElementById(`span-card-${spanId}`)
      ?.scrollIntoView({ behavior: "smooth", block: "center" });
  };
  const rules = contractRuleResults(detail);
  const hasRules = rules.failed.length + rules.passed.length + rules.notChecked.length > 0;

  const fetchMarkdown = async (): Promise<string | null> => {
    if (markdownPreview !== null) return markdownPreview;
    setLoadingMarkdown(true);
    try {
      const md = await getEngineeringReportMarkdown(run.id);
      setMarkdownPreview(md);
      return md;
    } catch (err) {
      const status = (err as { status?: number })?.status;
      if (status === 401) {
        onAuthError("API key required to fetch Engineering incident reports.");
      } else if (status === 403) {
        onNotify("Your API key lacks Engineer scope required for Engineering bundles.", "error");
      } else {
        onNotify(
          err instanceof Error ? err.message : "Failed to load Markdown incident bundle.",
          "error",
        );
      }
      return null;
    } finally {
      setLoadingMarkdown(false);
    }
  };

  const handleCopyMarkdown = async () => {
    const md = await fetchMarkdown();
    if (!md) return;
    const ok = await copyToClipboard(md);
    if (ok) {
      onNotify("Copied Engineering Markdown bundle to clipboard.", "success");
    } else {
      onNotify("Could not copy to clipboard — open Markdown Preview to copy manually.", "info");
      setShowMarkdown(true);
    }
  };

  const handleToggleMarkdown = async () => {
    if (showMarkdown) {
      setShowMarkdown(false);
      return;
    }
    const md = await fetchMarkdown();
    if (md !== null) {
      setShowMarkdown(true);
    }
  };

  const handleDownloadJson = async () => {
    setDownloadingJson(true);
    try {
      const bundle = await getEngineeringReportJson(run.id);
      downloadJsonFile(`failuremode-incident-${run.id}.json`, bundle);
      onNotify(`Downloaded failuremode-incident-${run.id}.json`, "success");
    } catch (err) {
      const status = (err as { status?: number })?.status;
      if (status === 401) {
        onAuthError("API key required to download Engineering JSON bundles.");
      } else if (status === 403) {
        onNotify("Your API key lacks Engineer scope required for Engineering bundles.", "error");
      } else {
        onNotify(
          err instanceof Error ? err.message : "Failed to download JSON incident bundle.",
          "error",
        );
      }
    } finally {
      setDownloadingJson(false);
    }
  };

  const handleCopyRunId = async () => {
    const ok = await copyToClipboard(run.id);
    if (ok) onNotify("Copied run ID.", "info");
  };

  const handleCopyLink = async () => {
    const ok = await copyToClipboard(runLink(run.id));
    if (ok) {
      onNotify("Link to this run copied.", "success");
    } else {
      onNotify("Could not copy to the clipboard.", "error");
    }
  };

  const loadSlackPreview = async (audience: "operator" | "engineering") => {
    setSlackAudience(audience);
    setLoadingSlack(true);
    try {
      const payload = await getRunSlackPayload(run.id, audience);
      setSlackPayload(payload);
      setShowSlackPreview(true);
    } catch (err) {
      const status = (err as { status?: number })?.status;
      if (status === 401) {
        onAuthError("API key required to preview Slack alert payloads.");
      } else {
        onNotify(
          err instanceof Error ? err.message : "Failed to load Slack Block Kit preview.",
          "error",
        );
      }
    } finally {
      setLoadingSlack(false);
    }
  };

  const handleToggleSlackPreview = async () => {
    if (showSlackPreview) {
      setShowSlackPreview(false);
      return;
    }
    await loadSlackPreview(slackAudience);
  };

  const handleCopySlackJson = async () => {
    if (!slackPayload) return;
    const ok = await copyToClipboard(JSON.stringify(slackPayload, null, 2));
    if (ok) {
      onNotify("Copied Slack Block Kit JSON payload to clipboard.", "success");
    }
  };

  return (
    <div className="inspector-panel">
      {/* Top header & bundle actions */}
      <div className="inspector-header">
        <div className="inspector-title-block">
          <div className="inspector-status-row">
            <span className={`verdict-badge ${verdictClass(kind)}`} data-label-kind={kind}>
              <VerdictIcon kind={kind} size={14} />
              <span>{verdictLabel(kind)}</span>
            </span>
            <span className={`severity-badge severity-${eng.severity}`}>
              {eng.severity.toUpperCase()}
            </span>
            <span className="confidence-pill mono">
              Confidence: {formatConfidence(eng.confidence)}
            </span>
          </div>

          <div className="inspector-agent-row">
            <h2 className="inspector-agent-name">
              {run.identity.agent_id}
              {run.sample ? <span className="mono-chip sample-tag">sample</span> : null}
            </h2>
            <button
              type="button"
              className="copy-id-btn mono"
              onClick={handleCopyRunId}
              title="Copy full Run UUID"
            >
              <span>{run.id}</span>
              <CopyIcon size={12} />
            </button>
          </div>
        </div>

        <div className="inspector-actions">
          <button
            type="button"
            className="btn btn-primary btn-sm"
            onClick={handleCopyMarkdown}
            disabled={loadingMarkdown}
          >
            <CopyIcon size={14} />
            <span>{loadingMarkdown ? "Loading…" : "Copy Markdown Bundle"}</span>
          </button>
          <button
            type="button"
            className="btn btn-secondary btn-sm"
            title="Copies a link that opens this run in the dashboard"
            onClick={() => void handleCopyLink()}
          >
            <LinkChainIcon size={14} />
            <span>Copy link</span>
          </button>
          <button
            type="button"
            className="btn btn-secondary btn-sm"
            onClick={handleToggleMarkdown}
            disabled={loadingMarkdown}
          >
            <FileTextIcon size={14} />
            <span>{showMarkdown ? "Hide Markdown" : "Preview Markdown"}</span>
          </button>
          <button
            type="button"
            className="btn btn-secondary btn-sm"
            onClick={handleToggleSlackPreview}
            disabled={loadingSlack}
          >
            <SparklesIcon size={14} />
            <span>{showSlackPreview ? "Hide Slack Card" : "Slack Card Preview"}</span>
          </button>
          <button
            type="button"
            className="btn btn-secondary btn-sm"
            onClick={handleDownloadJson}
            disabled={downloadingJson}
          >
            <DownloadIcon size={14} />
            <span>{downloadingJson ? "Downloading…" : "Download JSON Bundle"}</span>
          </button>
        </div>
      </div>

      {/* Dual-audience Slack Block Kit preview drawer */}
      {showSlackPreview && slackPayload && (
        <div className="slack-preview-box">
          <div className="slack-preview-header">
            <div className="slack-preview-tabs">
              <button
                type="button"
                className={`btn btn-xs ${slackAudience === "operator" ? "btn-primary" : "btn-secondary"}`}
                onClick={() => void loadSlackPreview("operator")}
              >
                #team-agents (Operator)
              </button>
              <button
                type="button"
                className={`btn btn-xs ${slackAudience === "engineering" ? "btn-primary" : "btn-secondary"}`}
                onClick={() => void loadSlackPreview("engineering")}
              >
                #agent-ops (Engineering)
              </button>
            </div>
            <button
              type="button"
              className="btn btn-secondary btn-xs"
              onClick={() => void handleCopySlackJson()}
            >
              <CopyIcon size={12} />
              <span>Copy Block Kit JSON</span>
            </button>
          </div>
          <div className="slack-card-render">
            <div className="slack-bot-meta">
              <strong>FailureMode</strong>
              <span className="slack-app-badge">APP</span>
              <span className="slack-channel-label">
                {slackAudience === "operator" ? "Operator Channel" : "Engineering Channel"}
              </span>
            </div>
            {slackPayload.blocks.map((block, idx) => {
              const btype = String(block.type ?? "");
              if (btype === "header") {
                const text = String((block.text as { text?: string } | undefined)?.text ?? "");
                return (
                  <div key={idx} className="slack-block-header">
                    {text}
                  </div>
                );
              }
              if (btype === "section") {
                const text = String((block.text as { text?: string } | undefined)?.text ?? "");
                return (
                  <pre key={idx} className="slack-block-section">
                    {text}
                  </pre>
                );
              }
              if (btype === "actions") {
                const elements = (block.elements as Array<{ text?: { text?: string }; style?: string }>) ?? [];
                return (
                  <div key={idx} className="slack-block-actions">
                    {elements.map((el, eIdx) => (
                      <span
                        key={eIdx}
                        className={`slack-mock-btn slack-mock-${el.style ?? "default"}`}
                      >
                        {el.text?.text ?? "Action"}
                      </span>
                    ))}
                  </div>
                );
              }
              if (btype === "context") {
                const elements = (block.elements as Array<{ text?: string }>) ?? [];
                return (
                  <div key={idx} className="slack-block-context">
                    {elements.map((el) => el.text ?? "").join(" • ")}
                  </div>
                );
              }
              return null;
            })}
          </div>
        </div>
      )}

      {/* Markdown preview drawer */}
      {showMarkdown && markdownPreview !== null && (
        <div className="markdown-preview-box">
          <div className="markdown-preview-header">
            <span className="subsection-label">Engineering Incident Bundle (Markdown)</span>
            <button
              type="button"
              className="btn btn-secondary btn-xs"
              onClick={() => void handleCopyMarkdown()}
            >
              <CopyIcon size={12} />
              <span>Copy</span>
            </button>
          </div>
          <pre className="code-block markdown-pre">{markdownPreview}</pre>
        </div>
      )}

      {/* Why a run came back for review, in the server's own words */}
      {kind === "needs_review" && (
        <div className="review-reason" role="note" data-testid="inspector-review-reason">
          <AlertTriangleIcon size={16} />
          <div>
            <p className="review-reason-text">{report.operator.what_happened}</p>
            <p className="review-reason-impact">{report.operator.impact}</p>
          </div>
        </div>
      )}

      {/* The same run in plain words: what happened, and where and when */}
      <div className="inspector-section plain-words" data-testid="inspector-plain">
        <div className="plain-label">In plain words</div>
        {kind !== "needs_review" && (
          <p className="plain-words-what">{report.operator.what_happened}</p>
        )}
        <p className="plain-words-when">
          The run started {formatExactTimestamp(run.started_at)} and took{" "}
          {formatDurationMs(durationMs)}.
        </p>
        {steps.length > 0 && (
          <>
            <div className="plain-words-sub">Where and when it went wrong</div>
            <ul className="plain-steps">
              {steps.slice(0, MAX_PLAIN_STEPS).map((step, idx) => (
                <li key={`${step.spanId ?? "run"}-${idx}`}>
                  <span>{step.text}</span>
                  {step.spanId && (
                    <button
                      type="button"
                      className="link-btn plain-step-link"
                      onClick={() => showStep(step.spanId as string)}
                    >
                      Show this step
                    </button>
                  )}
                </li>
              ))}
            </ul>
            {steps.length > MAX_PLAIN_STEPS && (
              <p className="coverage-more">
                {steps.length - MAX_PLAIN_STEPS} more flagged{" "}
                {steps.length - MAX_PLAIN_STEPS === 1 ? "step is" : "steps are"} in the list of
                findings below.
              </p>
            )}
          </>
        )}
        {kind === "silent_failure" && (
          <p className="plain-words-impact">{report.operator.impact}</p>
        )}
        {closing && (
          <>
            <div className="plain-words-sub">What the agent said at the end</div>
            <p className="plain-words-closing">{closing}</p>
          </>
        )}
        <p className="coverage-more">
          Everything below is the technical record of this run, for whoever fixes the agent.
        </p>
      </div>

      {/* How much of the run was checked */}
      <div className="inspector-section" data-testid="inspector-coverage">
        <div className="plain-label">What was checked</div>
        {coverage ? (
          <>
            <p className="coverage-summary">{coverageLine(coverage)}</p>
            {shortened && (
              <p className="coverage-summary" data-testid="inspector-shortened">
                {shortenedSentence(shortened)}
              </p>
            )}
            <p className="coverage-more">
              {coverage.closing_message_captured
                ? "The agent's closing message was captured."
                : "Without it, what the agent told you was not checked."}{" "}
              {coverage.volume_baseline_applied
                ? "The amount of output was compared with earlier runs of the same job."
                : "The amount of output was not compared with earlier runs."}
            </p>
            <div className="identity-grid coverage-grid">
              <div className="identity-cell">
                <span className="identity-label">tool_calls</span>
                <span className="identity-value mono">{coverage.tool_calls}</span>
              </div>
              <div className="identity-cell">
                <span className="identity-label">inspected</span>
                <span className="identity-value mono">{coverage.inspected}</span>
              </div>
              <div className="identity-cell">
                <span className="identity-label">skipped_workspace</span>
                <span className="identity-value mono">{coverage.skipped_workspace}</span>
              </div>
              <div className="identity-cell">
                <span className="identity-label">without_result</span>
                <span className="identity-value mono">{coverage.without_result}</span>
              </div>
              {(coverage.too_large_to_keep ?? 0) > 0 && (
                <div className="identity-cell">
                  <span className="identity-label">too_large_to_keep</span>
                  <span className="identity-value mono">{coverage.too_large_to_keep}</span>
                </div>
              )}
            </div>
          </>
        ) : (
          <p className="coverage-summary">{COVERAGE_NOT_COUNTED}</p>
        )}
      </div>

      {/* Contract rules: broken, met, and not checked */}
      {hasRules && (
        <div className="inspector-section" data-testid="inspector-rules">
          <div className="plain-label">Contract rules on this run</div>
          {rules.itemsRead && (
            <p className="rule-group-help" data-testid="rules-items-read">
              FailureMode {rules.itemsRead}.
            </p>
          )}
          {rules.countBasis && (
            <p className="rule-group-help" data-testid="rules-count-basis">
              For the limit on the number of results, FailureMode {rules.countBasis}.
            </p>
          )}
          {rules.failed.length > 0 && (
            <div className="rule-group" data-rule-group="failed">
              <div className="rule-group-title">Failed ({rules.failed.length})</div>
              <ul className="rule-list">
                {rules.failed.map((rule, idx) => (
                  <li key={idx}>{rule}</li>
                ))}
              </ul>
            </div>
          )}
          {rules.passed.length > 0 && (
            <div className="rule-group" data-rule-group="passed">
              <div className="rule-group-title">Passed ({rules.passed.length})</div>
              <ul className="rule-list">
                {rules.passed.map((rule, idx) => (
                  <li key={idx}>{rule}</li>
                ))}
              </ul>
            </div>
          )}
          {rules.notChecked.length > 0 && (
            <div className="rule-group rule-group-unchecked" data-rule-group="not-checked">
              <div className="rule-group-title">Not checked ({rules.notChecked.length})</div>
              <ul className="rule-list">
                {rules.notChecked.map((rule, idx) => (
                  <li key={idx}>{ruleWithReason(rule, rules.reasons)}</li>
                ))}
              </ul>
              <WhyRulesNotChecked help={rulesNotCheckedHelp(detail.analyzed.tier1, modelCritic)} />
            </div>
          )}
        </div>
      )}

      {/* Failure Taxonomy Codes */}
      <div className="inspector-section">
        <div className="subsection-label">Failure types found</div>
        {eng.failure_codes.length > 0 ? (
          <div className="taxonomy-badges-row">
            {eng.failure_codes.map((code) => (
              <span key={code} className="taxonomy-badge mono">
                {code}
              </span>
            ))}
          </div>
        ) : (
          <span className="taxonomy-clean-pill">
            {kind === "nothing_to_check"
              ? "NONE — no outside tool result to check"
              : "NONE — All checks passed"}
          </span>
        )}
        {eng.evidence_summary && (
          <p className="evidence-summary-text">{eng.evidence_summary}</p>
        )}
      </div>

      {/* Identity & Runtime Grid */}
      <div className="identity-grid">
        <div className="identity-cell">
          <span className="identity-label">department_id</span>
          <span className="identity-value mono">{run.identity.department_id}</span>
        </div>
        <div className="identity-cell">
          <span className="identity-label">user_id</span>
          <span className="identity-value mono">{run.identity.user_id}</span>
        </div>
        <div className="identity-cell">
          <span className="identity-label">host_id</span>
          <span className="identity-value mono">{run.identity.host_id}</span>
        </div>
        <div className="identity-cell">
          <span className="identity-label">deployment_mode</span>
          <span className={`deploy-pill deploy-${run.identity.deployment_mode} mono`}>
            {formatEngineeringDeployment(run.identity.deployment_mode)}
          </span>
        </div>
        <div className="identity-cell">
          <span className="identity-label">model</span>
          <span className="identity-value mono">{run.identity.model ?? "—"}</span>
        </div>
        <div className="identity-cell">
          <span className="identity-label">duration_ms</span>
          <span className="identity-value mono">
            {durationMs}ms ({formatDurationMs(durationMs)})
          </span>
        </div>
        <div className="identity-cell">
          <span className="identity-label">output_item_count</span>
          <span className="identity-value mono">
            {run.output_item_count ?? "—"}
          </span>
        </div>
        <div className="identity-cell">
          <span className="identity-label">run_status / ended</span>
          <span className="identity-value mono" title={formatExactTimestamp(run.ended_at)}>
            {run.status} • {formatRelativeTime(run.ended_at)}
          </span>
        </div>
      </div>

      {/* Redaction Summary Banner */}
      <div
        className={`redaction-banner ${
          eng.redaction_summary.secrets_scrubbed > 0 ? "redaction-active" : "redaction-zero"
        }`}
      >
        <div className="redaction-banner-left">
          <ShieldLockIcon size={17} />
          <div>
            <strong>
              {eng.redaction_summary.secrets_scrubbed}{" "}
              {eng.redaction_summary.secrets_scrubbed === 1 ? "secret" : "secrets"} scrubbed
            </strong>
            <span className="redaction-subtext">
              {" "}
              before storage, critic analysis, and export
            </span>
            {binaryNotStored > 0 && (
              <span className="redaction-subtext" data-testid="inspector-binary-not-stored">
                {" "}
                {binaryNotStored === 1
                  ? `1 image or other binary payload (${plainSize(binaryBytes)}) was not stored.`
                  : `${binaryNotStored} images or other binary payloads (${plainSize(binaryBytes)}) were not stored.`}{" "}
                FailureMode keeps text only.
              </span>
            )}
          </div>
        </div>
        <div className="redaction-chips">
          {eng.redaction_summary.categories.map((cat) => (
            <span key={cat} className="redaction-cat-chip mono">
              {cat}
            </span>
          ))}
          {eng.redaction_summary.stages.map((stage) => (
            <span key={stage} className="redaction-stage-chip mono">
              stage:{stage}
            </span>
          ))}
        </div>
      </div>

      {/* Baseline Drift Chart */}
      {eng.baseline && <BaselineChart baseline={eng.baseline} />}

      {/* Tier-1 Rule Triggers */}
      <div className="inspector-section">
        <div className="section-header-inline">
          <span className="subsection-label">
            What the rules found ({eng.tier1_findings.length})
          </span>
        </div>

        {eng.tier1_findings.length === 0 ? (
          <div className="muted-empty">No rule found a problem in this run.</div>
        ) : (
          <div className="findings-list">
            {eng.tier1_findings.map((finding, idx) => {
              const isOpen = Boolean(expandedFindings[idx]);
              return (
                <div key={`${finding.code}-${idx}`} className="finding-card">
                  <div className="finding-top">
                    <div className="finding-badges">
                      <span className="taxonomy-badge mono">{finding.code}</span>
                      <span className={`severity-badge severity-${finding.severity}`}>
                        {finding.severity}
                      </span>
                      <span className="confidence-pill mono">
                        {formatConfidence(finding.confidence)}
                      </span>
                    </div>
                    <button
                      type="button"
                      className="btn btn-secondary btn-xs"
                      onClick={() =>
                        setExpandedFindings((prev) => ({ ...prev, [idx]: !prev[idx] }))
                      }
                    >
                      {isOpen ? <ChevronDownIcon size={13} /> : <ChevronRightIcon size={13} />}
                      <span>Evidence JSON</span>
                    </button>
                  </div>

                  <p className="finding-message">{finding.message}</p>

                  {finding.span_ids.length > 0 && (
                    <div className="finding-spans-row">
                      <span className="finding-spans-label">Steps involved:</span>
                      {finding.span_ids.map((sid) => (
                        <button
                          key={sid}
                          type="button"
                          className="span-link-chip mono"
                          onClick={() => setFocusedSpanId(sid)}
                          title="Jump to span in timeline"
                        >
                          {sid}
                        </button>
                      ))}
                    </div>
                  )}

                  {isOpen && (
                    <div className="finding-evidence">
                      <RedactedJson value={finding.evidence} />
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </div>

      {/* Tier-2 Critic Ledger */}
      {critic && (
        <div className="critic-card">
          <div className="critic-card-header">
            <div className="critic-title-row">
              <SparklesIcon size={16} className="text-indigo" />
              <span className="subsection-label" title={critic.provider}>
                {criticCallFailed(critic.provider)
                  ? `Second review failed: ${criticProviderLabel(critic.provider)} did not answer (run marked Needs review)`
                  : secondReviewLabel(critic.provider)}
              </span>
            </div>
            <div className="critic-meta-row">
              <span className={`verdict-badge verdict-${critic.status}`}>
                {critic.status === "silent_failure"
                  ? verdictLabel("silent_failure")
                  : critic.status === "caveat"
                    ? verdictLabel("needs_review")
                    : "No problem found"}
              </span>
              <span className="confidence-pill mono">{formatConfidence(critic.confidence)}</span>
            </div>
          </div>

          {critic.failure_codes.length > 0 && (
            <div className="taxonomy-badges-row critic-codes">
              {critic.failure_codes.map((code) => (
                <span key={code} className="taxonomy-badge mono">
                  {code}
                </span>
              ))}
            </div>
          )}

          <p className="critic-diagnosis">{critic.engineering_diagnosis}</p>

          {critic.offending_span_ids.length > 0 && (
            <div className="finding-spans-row">
              <span className="finding-spans-label">Cited spans:</span>
              {critic.offending_span_ids.map((sid) => (
                <button
                  key={sid}
                  type="button"
                  className="span-link-chip mono"
                  onClick={() => setFocusedSpanId(sid)}
                >
                  {sid}
                </button>
              ))}
            </div>
          )}
        </div>
      )}

      {/* Chronological Redacted Span Timeline */}
      <div className="inspector-section">
        <div className="section-header-inline">
          <span className="subsection-label">
            Every step, in order ({countOf(run.spans.length, "step")})
          </span>
          <span className="redacted-legend">
            <span className="redacted-token">[REDACTED:...]</span> = scrubbed payload token
          </span>
        </div>

        <SpanTimeline
          spans={run.spans}
          runStartedAt={run.started_at}
          runEndedAt={run.ended_at}
          offendingSpanIds={eng.span_ids}
          focusedSpanId={focusedSpanId}
        />
      </div>

      {/* Redacted Final Output */}
      <div className="inspector-section">
        <button
          type="button"
          className="collapsible-header-btn"
          onClick={() => setShowFinalOutput((v) => !v)}
          aria-expanded={showFinalOutput}
        >
          {showFinalOutput ? <ChevronDownIcon size={15} /> : <ChevronRightIcon size={15} />}
          <span className="subsection-label">{"The agent's final output, scrubbed"}</span>
        </button>
        {showFinalOutput && (
          <div className="final-output-box">
            <RedactedJson value={run.final_output} />
          </div>
        )}
      </div>

      {/* Operator Feedback & Escalations */}
      {feedback.length > 0 && (
        <div className="inspector-section">
          <span className="subsection-label">
            Operator Feedback &amp; Escalations ({feedback.length})
          </span>
          <div className="eng-feedback-list">
            {feedback.map((fb, idx) => (
              <div key={`${fb.created_at}-${idx}`} className="eng-feedback-row">
                <span className={`feedback-status-pill feedback-${fb.kind}`}>
                  {feedbackLabel(fb.kind, workspace)}
                </span>
                <span className="mono eng-feedback-actor">{fb.actor}</span>
                {fb.note && <span className="eng-feedback-note">“{fb.note}”</span>}
                <span className="eng-feedback-time" title={formatExactTimestamp(fb.created_at)}>
                  {formatRelativeTime(fb.created_at)}
                </span>
              </div>
            ))}
          </div>
        </div>
      )}
    </div>
  );
};
