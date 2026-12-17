import type {
  AddFeedbackRequest,
  AuditListResponse,
  CaptureState,
  ContractProposal,
  DailyStatsResponse,
  FleetSummary,
  ApiKeyView,
  HealthResponse,
  RoleScope,
  SessionResponse,
  IncidentBundleJson,
  IssueStatus,
  LinearConnectionTest,
  LinearCreatedIssue,
  ListContractsResponse,
  ListIssuesResponse,
  ListRunsParams,
  ListRunsResponse,
  MissionContract,
  NotificationOutcome,
  PublicIntegrationSettings,
  PublicScrubRule,
  RunDetailResponse,
  RunFeedback,
  StorageStatsResponse,
  SuppressionRule,
  SyncFlushReport,
  SystemProblemsResponse,
  TrackedIssue,
  TriageRecommendation,
  UpdateSettingsPayload,
} from "./types";

const API_KEY_STORAGE_KEY = "failuremode_api_key";

export class ApiError extends Error {
  readonly status: number;
  readonly code: string;

  constructor(status: number, code: string, message: string) {
    super(message);
    this.name = "ApiError";
    this.status = status;
    this.code = code;
  }
}

export function getStoredApiKey(): string {
  try {
    return sessionStorage.getItem(API_KEY_STORAGE_KEY) ?? "";
  } catch {
    return "";
  }
}

export function setStoredApiKey(key: string): void {
  try {
    const trimmed = key.trim();
    if (trimmed) {
      sessionStorage.setItem(API_KEY_STORAGE_KEY, trimmed);
    } else {
      sessionStorage.removeItem(API_KEY_STORAGE_KEY);
    }
  } catch {
    // Ignore storage access errors in restricted contexts.
  }
}

function buildHeaders(extra?: HeadersInit): Headers {
  const headers = new Headers(extra);
  const apiKey = getStoredApiKey();
  if (apiKey) {
    headers.set("Authorization", `Bearer ${apiKey}`);
  }
  return headers;
}

async function parseErrorResponse(res: Response): Promise<ApiError> {
  const status = res.status;
  let code = `http_${status}`;
  let message = res.statusText || `Request failed with status ${status}`;

  try {
    const text = await res.text();
    if (text) {
      try {
        const parsed = JSON.parse(text) as {
          error?: { code?: string; message?: string };
          message?: string;
        };
        if (parsed.error) {
          code = parsed.error.code ?? code;
          message = parsed.error.message ?? message;
        } else if (parsed.message) {
          message = parsed.message;
        } else {
          message = text;
        }
      } catch {
        message = text;
      }
    }
  } catch {
    // Use default message.
  }

  return new ApiError(status, code, message);
}

async function requestJson<T>(path: string, init?: RequestInit): Promise<T> {
  const headers = buildHeaders(init?.headers);
  if (init?.body && !headers.has("Content-Type")) {
    headers.set("Content-Type", "application/json");
  }

  const res = await fetch(path, {
    ...init,
    headers,
  });

  if (!res.ok) {
    throw await parseErrorResponse(res);
  }

  return (await res.json()) as T;
}

async function requestText(path: string, init?: RequestInit): Promise<string> {
  const headers = buildHeaders(init?.headers);
  const res = await fetch(path, {
    ...init,
    headers,
  });

  if (!res.ok) {
    throw await parseErrorResponse(res);
  }

  return await res.text();
}

export function getHealth(): Promise<HealthResponse> {
  return requestJson<HealthResponse>("/healthz");
}

export function listRuns(params: ListRunsParams = {}): Promise<ListRunsResponse> {
  const qs = new URLSearchParams();
  if (params.department_id) qs.set("department_id", params.department_id);
  if (params.user_id) qs.set("user_id", params.user_id);
  if (params.agent_id) qs.set("agent_id", params.agent_id);
  if (params.host_id) qs.set("host_id", params.host_id);
  if (params.deployment_mode) qs.set("deployment_mode", params.deployment_mode);
  if (params.status) qs.set("status", params.status);
  if (typeof params.limit === "number") qs.set("limit", String(params.limit));
  if (typeof params.offset === "number") qs.set("offset", String(params.offset));

  const query = qs.toString();
  return requestJson<ListRunsResponse>(query ? `/v1/runs?${query}` : "/v1/runs");
}

export function addSampleRuns(): Promise<unknown> {
  return requestJson<unknown>("/v1/sample-runs", {
    method: "POST",
    body: JSON.stringify({ set: "three" }),
  });
}

export function getRunDetail(runId: string): Promise<RunDetailResponse> {
  return requestJson<RunDetailResponse>(`/v1/runs/${encodeURIComponent(runId)}`);
}

export function getEngineeringReportMarkdown(runId: string): Promise<string> {
  return requestText(
    `/v1/runs/${encodeURIComponent(runId)}/report?audience=engineering&format=markdown`,
  );
}

export function getEngineeringReportJson(runId: string): Promise<IncidentBundleJson> {
  return requestJson<IncidentBundleJson>(
    `/v1/runs/${encodeURIComponent(runId)}/report?audience=engineering&format=json`,
  );
}

export interface SlackBlockKitPayload {
  text: string;
  blocks: Array<Record<string, unknown>>;
}

export function getRunSlackPayload(
  runId: string,
  audience: "operator" | "engineering" | "both",
): Promise<SlackBlockKitPayload> {
  return requestJson<SlackBlockKitPayload>(
    `/v1/runs/${encodeURIComponent(runId)}/report?audience=${audience}&format=slack`,
  );
}

export type FeedbackResponse = RunFeedback & {
  notification?: NotificationOutcome;
  /** Set when the note was saved but did less than it does for an engineer, in plain words. */
  limited?: string;
};

export function submitRunFeedback(
  runId: string,
  payload: AddFeedbackRequest,
): Promise<FeedbackResponse> {
  return requestJson<FeedbackResponse>(`/v1/runs/${encodeURIComponent(runId)}/feedback`, {
    method: "POST",
    body: JSON.stringify(payload),
  });
}

export function getSystemProblems(): Promise<SystemProblemsResponse> {
  return requestJson<SystemProblemsResponse>("/v1/system/problems");
}

export function getCapture(): Promise<CaptureState> {
  return requestJson<CaptureState>("/v1/capture");
}

/** Pauses recording. `forMinutes` of null means until someone resumes. */
export function pauseCapture(forMinutes: number | null): Promise<CaptureState> {
  return requestJson<CaptureState>("/v1/capture/pause", {
    method: "POST",
    body: JSON.stringify({ for_minutes: forMinutes }),
  });
}

export function resumeCapture(): Promise<CaptureState> {
  return requestJson<CaptureState>("/v1/capture/resume", {
    method: "POST",
  });
}

export function getDailyStats(days = 14): Promise<DailyStatsResponse> {
  return requestJson<DailyStatsResponse>(`/v1/stats/daily?days=${days}`);
}

export function sendTestAlert(): Promise<NotificationOutcome> {
  return requestJson<NotificationOutcome>("/v1/settings/test-alert", {
    method: "POST",
  });
}

export function getFleetSummary(departmentId?: string): Promise<FleetSummary> {
  const qs = departmentId ? `?department_id=${encodeURIComponent(departmentId)}` : "";
  return requestJson<FleetSummary>(`/v1/fleet/summary${qs}`);
}

export function listContracts(departmentId?: string): Promise<ListContractsResponse> {
  const qs = departmentId ? `?department_id=${encodeURIComponent(departmentId)}` : "";
  return requestJson<ListContractsResponse>(`/v1/contracts${qs}`);
}

export function upsertContract(
  agentId: string,
  contract: MissionContract,
): Promise<MissionContract> {
  return requestJson<MissionContract>(`/v1/contracts/${encodeURIComponent(agentId)}`, {
    method: "PUT",
    body: JSON.stringify(contract),
  });
}

export interface DeletedContract {
  deleted: boolean;
  department: string;
  agent_id: string;
}

/** Removes an agent's contract. Its runs are kept. */
export function deleteContract(
  agentId: string,
  department: string,
): Promise<DeletedContract> {
  const qs = new URLSearchParams({ department_id: department });
  return requestJson<DeletedContract>(`/v1/contracts/${encodeURIComponent(agentId)}?${qs.toString()}`, {
    method: "DELETE",
  });
}

export function listAudit(limit = 100, departmentId?: string): Promise<AuditListResponse> {
  const qs = new URLSearchParams();
  qs.set("limit", String(limit));
  if (departmentId) qs.set("department_id", departmentId);
  return requestJson<AuditListResponse>(`/v1/audit?${qs.toString()}`);
}

export function triggerSync(): Promise<SyncFlushReport> {
  return requestJson<SyncFlushReport>("/v1/sync/trigger", {
    method: "POST",
  });
}

export function listIssues(departmentId?: string): Promise<ListIssuesResponse> {
  const qs = departmentId ? `?department_id=${encodeURIComponent(departmentId)}` : "";
  return requestJson<ListIssuesResponse>(`/v1/issues${qs}`);
}

export function updateIssueStatus(
  fingerprint: string,
  status: IssueStatus,
  resolutionNote?: string,
): Promise<TrackedIssue> {
  return requestJson<TrackedIssue>(`/v1/issues/${encodeURIComponent(fingerprint)}`, {
    method: "PATCH",
    body: JSON.stringify({ status, resolution_note: resolutionNote }),
  });
}

export function getIssueTriage(fingerprint: string): Promise<TriageRecommendation> {
  return requestJson<TriageRecommendation>(
    `/v1/issues/${encodeURIComponent(fingerprint)}/triage`,
  );
}

export function createLinearIssueFromTracked(
  fingerprint: string,
  teamId?: string,
): Promise<LinearCreatedIssue> {
  return requestJson<LinearCreatedIssue>(
    `/v1/issues/${encodeURIComponent(fingerprint)}/linear`,
    {
      method: "POST",
      body: JSON.stringify({ team_id: teamId }),
    },
  );
}

export function getReplayFixture(runId: string): Promise<Record<string, unknown>> {
  return requestJson<Record<string, unknown>>(
    `/v1/runs/${encodeURIComponent(runId)}/replay-fixture`,
  );
}

export function getContractProposal(runId: string): Promise<ContractProposal> {
  return requestJson<ContractProposal>(
    `/v1/runs/${encodeURIComponent(runId)}/contract-proposal`,
  );
}

export function listSuppressions(): Promise<SuppressionRule[]> {
  return requestJson<SuppressionRule[]>("/v1/suppressions");
}

export async function deleteSuppression(id: string): Promise<void> {
  const headers = buildHeaders();
  const res = await fetch(`/v1/suppressions/${encodeURIComponent(id)}`, {
    method: "DELETE",
    headers,
  });
  if (!res.ok) {
    throw await parseErrorResponse(res);
  }
}

export function getSession(): Promise<SessionResponse> {
  return requestJson<SessionResponse>("/v1/session");
}

/** Asks the server what a key may open, before that key is saved. */
export async function checkApiKey(key: string): Promise<SessionResponse> {
  const res = await fetch("/v1/session", { headers: { Authorization: `Bearer ${key}` } });
  if (!res.ok) {
    throw await parseErrorResponse(res);
  }
  return (await res.json()) as SessionResponse;
}

export function listApiKeys(): Promise<{ keys: ApiKeyView[] }> {
  return requestJson<{ keys: ApiKeyView[] }>("/v1/keys");
}

export function createApiKey(payload: {
  name: string;
  department_id?: string;
  scopes: RoleScope[];
}): Promise<{ record: ApiKeyView; plaintext_key: string }> {
  return requestJson<{ record: ApiKeyView; plaintext_key: string }>("/v1/keys", {
    method: "POST",
    body: JSON.stringify(payload),
  });
}

export function revokeApiKey(id: string): Promise<{ revoked: boolean; id: string }> {
  return requestJson<{ revoked: boolean; id: string }>(`/v1/keys/${encodeURIComponent(id)}`, {
    method: "DELETE",
  });
}

export function listScrubRules(): Promise<PublicScrubRule[]> {
  return requestJson<PublicScrubRule[]>("/v1/security/scrub-rules");
}

export function previewScrubRule(payload: {
  label: string;
  kind: string;
  example: string;
}): Promise<PublicScrubRule> {
  return requestJson<PublicScrubRule>("/v1/security/scrub-rules/preview", {
    method: "POST",
    body: JSON.stringify(payload),
  });
}

export function createScrubRule(payload: {
  label: string;
  kind: string;
  example: string;
}): Promise<PublicScrubRule> {
  return requestJson<PublicScrubRule>("/v1/security/scrub-rules", {
    method: "POST",
    body: JSON.stringify(payload),
  });
}

export function deleteScrubRule(id: string): Promise<PublicScrubRule[]> {
  return requestJson<PublicScrubRule[]>(`/v1/security/scrub-rules/${encodeURIComponent(id)}`, {
    method: "DELETE",
  });
}

export function getSettings(): Promise<PublicIntegrationSettings> {
  return requestJson<PublicIntegrationSettings>("/v1/settings");
}

export function updateSettings(
  payload: UpdateSettingsPayload,
): Promise<PublicIntegrationSettings> {
  return requestJson<PublicIntegrationSettings>("/v1/settings", {
    method: "PUT",
    body: JSON.stringify(payload),
  });
}

export function testSlackSettings(
  audience: "operator" | "engineering",
  dryRun: boolean,
): Promise<{ sent: boolean; dry_run?: boolean; payload: SlackBlockKitPayload }> {
  return requestJson<{ sent: boolean; dry_run?: boolean; payload: SlackBlockKitPayload }>(
    "/v1/settings/test-slack",
    {
      method: "POST",
      body: JSON.stringify({ audience, dry_run: dryRun }),
    },
  );
}

export function testLinearSettings(apiKey?: string): Promise<LinearConnectionTest> {
  return requestJson<LinearConnectionTest>("/v1/settings/test-linear", {
    method: "POST",
    body: JSON.stringify({ api_key: apiKey || undefined }),
  });
}

export function getStorageStats(): Promise<StorageStatsResponse> {
  return requestJson<StorageStatsResponse>("/v1/storage/stats");
}
