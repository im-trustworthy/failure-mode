import React, { useState } from "react";
import { copyToClipboard } from "../utils/format";
import { DEFAULT_ADDRESS, forAddress, servedAddress } from "../utils/serverAddress";
import { SETUP_PATHS } from "../utils/setupPaths";
import { verdictLabel } from "../utils/verdictLabel";
import type { Workspace } from "../utils/workspace";
import { CopyIcon } from "./Icons";
import type { AudienceMode } from "./Sidebar";

export interface GuideStep {
  title: string;
  detail: string;
  command?: string;
}

export interface Guide {
  id: string;
  title: string;
  audience: string;
  summary: string;
  after: string;
  steps: GuideStep[];
}

export const GUIDES: Guide[] = [
  {
    id: "cloud",
    title: "Cloud bots",
    audience: "Grok Bot, Dots, Claude Duet, Muse",
    summary:
      "These assistants run on the vendor's computer. FailureMode watches them by sitting in front of a remote tool server you choose. Their built-in mail, chat, and browser stay on the vendor's side.",
    after:
      "Ask the bot to use the connected tool. Open Run health. The card uses the name you gave the wrapper, such as grok-bot. Each tool call is recorded as a card of its own. The wrapper does not see the bot's answer, so read the card as a record of the tool call, and open the trace to see what the tool returned.",
    steps: [
      {
        title: "Start the companion",
        detail: "Leave the local FailureMode dashboard running on this computer.",
        command: "failuremode local --port 4318",
      },
      {
        title: "Put a wrapper in front of one MCP server",
        detail:
          "Use the HTTPS address of a tool server you control. Catalog apps such as the vendor's Gmail connector do not pass through here.",
        command:
          "failuremode wrap-http \\\n  --upstream https://mcp.example.com \\\n  --port 4322 \\\n  --agent-id grok-bot \\\n  --server http://127.0.0.1:4318",
      },
      {
        title: "Publish the wrapper",
        detail:
          "The bot calls from the public internet, so it cannot use 127.0.0.1. A tunnel gives you an https address. Paste that address, not a key, into the bot.",
        command: "cloudflared tunnel --url http://127.0.0.1:4322",
      },
      {
        title: "Connect the bot",
        detail:
          "Grok Bot: Connect apps, Add a custom connector, Remote HTTPS. Dots: ChatGPT Plugins, Add custom MCP server. Claude Duet: Customize, Connectors, Add, Custom, Web. Muse: use a custom server URL if the connector screen has one. If Muse only offers catalog apps, those calls stay inside Meta.",
      },
      {
        title: "Send one test task",
        detail:
          "In the bot, attach the new connector and ask for a single read-only tool call. Then come back to Run health.",
      },
    ],
  },
  {
    id: "grok",
    title: "Grok on this computer",
    audience: "The local grok coding agent",
    summary:
      "The grok program on your machine can report every tool call when a task ends. This is separate from Grok Bot in the cloud.",
    after:
      "The next Grok task that uses a tool shows up as agent grok. A hidden tool error followed by a normal-looking answer is a silent failure.",
    steps: [
      {
        title: "Start the companion",
        detail: "The dashboard at http://127.0.0.1:4318 has to be up before Grok sends a run.",
        command: "failuremode local --port 4318",
      },
      {
        title: "Install the hooks",
        detail:
          "Save a hook file at ~/.grok/hooks/failuremode.json that runs failuremode hook on PostToolUse, PostToolUseFailure, and Stop. Leave the matcher off the Stop hook. Restart Grok and check /hooks.",
        command:
          "failuremode hook --event post-tool-use --server http://127.0.0.1:4318 --agent-id grok",
      },
      {
        title: "Keep the default model direct",
        detail:
          "Leave the default model on grok-build. Add a separate model named grok-via-failuremode whose base URL is http://127.0.0.1:4320/v1, and start the proxy only when you select that model.",
        command:
          "failuremode proxy --provider xai --port 4320 --agent-id grok --server http://127.0.0.1:4318",
      },
    ],
  },
  {
    id: "claude",
    title: "Claude Code",
    audience: "Claude Code on this computer",
    summary:
      "One command registers fail-open hooks so Claude Code reports tool calls when a turn ends. Claude Duet, the cloud assistant, uses the cloud-bots guide instead.",
    after:
      "Doctor should report the Claude hooks as passing. The next Claude Code turn shows up as agent claude-code.",
    steps: [
      {
        title: "Start the companion",
        detail: "Hooks send runs to the local dashboard. They still let Claude finish if the dashboard is down.",
        command: "failuremode local --port 4318",
      },
      {
        title: "Connect Claude Code",
        detail:
          "This writes the hooks into ~/.claude/settings.json and keeps a backup beside that file. Restart Claude Code afterward.",
        command: "failuremode connect claude",
      },
      {
        title: "Check the connection",
        detail: "The Claude hooks line should pass.",
        command: "failuremode doctor --server http://127.0.0.1:4318",
      },
    ],
  },
  {
    id: "openai",
    title: "OpenAI and Codex",
    audience: "Codex and the OpenAI Agents SDK",
    summary:
      "A local proxy records model calls. Codex keeps its normal profile, and you opt in when you want a session watched. Dots, the cloud assistant, uses the cloud-bots guide.",
    after:
      `A watched Codex session or Agents SDK run shows up as agent openai-agent. The card is ${verdictLabel("verified")} when an outside tool result was checked and nothing was wrong, ${verdictLabel("nothing_to_check")} when the session called no outside tool, and a silent failure only when a tool failed underneath a normal answer.`,
    steps: [
      {
        title: "Start the companion and the proxy",
        detail: "The proxy forwards to OpenAI and stores a scrubbed copy of the call.",
        command:
          "failuremode proxy --provider openai --port 4321 --agent-id openai-agent --server http://127.0.0.1:4318",
      },
      {
        title: "Add a Codex profile",
        detail:
          "Save openai_base_url = \"http://127.0.0.1:4321/v1\" in ~/.codex/failuremode.config.toml. Start Codex with that profile when the proxy is running. A plain codex launch stays direct.",
        command: "codex --profile failuremode",
      },
      {
        title: "Point an Agents SDK app at the proxy",
        detail:
          "Set OPENAI_BASE_URL to http://127.0.0.1:4321/v1 for that process. Leave OPENAI_API_KEY as it already is.",
      },
    ],
  },
  {
    id: "local",
    title: "A model on this computer",
    audience: "Ollama, LM Studio, or vLLM",
    summary:
      "The local model stays on your machine. FailureMode sits in front of its OpenAI-compatible port and records the call.",
    after:
      "A chat completion through the proxy shows up as agent local-llm. Install Ollama and run ollama serve if nothing is listening on port 11434 yet.",
    steps: [
      {
        title: "Start the local server",
        detail: "Ollama listens on port 11434. LM Studio is usually on port 1234.",
        command: "ollama serve",
      },
      {
        title: "Start the proxy in front of it",
        detail:
          "The upstream is the origin only. The client adds /v1 itself. Point OPENAI_BASE_URL at http://127.0.0.1:4324/v1.",
        command:
          "failuremode proxy --provider openai --upstream http://127.0.0.1:11434 --port 4324 --agent-id local-llm",
      },
    ],
  },
  {
    id: "org",
    title: "Your organization",
    audience: "A hub for every laptop and agent pod",
    summary:
      "Each machine scrubs secrets locally, then sends the redacted run to one hub inside your network. The hub scrubs again.",
    after:
      "Open the hub, enter the admin key, and switch to Engineering, then Fleet. Synced agents show as hub synced. Operators on the hub see the same plain-language cards, marked synced from local.",
    steps: [
      {
        title: "Create two keys",
        detail:
          "Put an admin key and a separate sync key in the environment. Each one should be at least 20 random characters. Keep them out of the command line.",
        command:
          "export FAILUREMODE_ADMIN_KEY=\"$(openssl rand -hex 24)\"\nexport FAILUREMODE_SYNC_API_KEY=\"$(openssl rand -hex 24)\"",
      },
      {
        title: "Start the hub",
        detail:
          "Bind localhost for a trial. In a VPC, bind the hub on the internal network and terminate TLS in front of it.",
        command:
          "failuremode server --host 127.0.0.1 --port 4319 --db /var/lib/failuremode/hub.db --sync-key \"$FAILUREMODE_SYNC_API_KEY\"",
      },
      {
        title: "Point each companion at the hub",
        detail:
          "Run this in the same shell that exported FAILUREMODE_SYNC_API_KEY, or the hub rejects the upload. Set the department to the team that owns the agent. Runs wait on disk if the hub is unreachable, then upload when it returns.",
        command:
          "failuremode local --port 4318 --department sales --sync-to http://127.0.0.1:4319",
      },
    ],
  },
];

interface GuidesViewProps {
  audience: AudienceMode;
  workspace: Workspace;
  showCommands?: boolean;
  onNotify: (message: string, tone?: "success" | "error" | "info") => void;
}

const AGENT_GUIDES = GUIDES.filter((item) => item.id !== "org");

export function defaultPathId(workspace: Workspace, audience: AudienceMode): string {
  if (workspace === "personal") return "solo";
  if (audience === "engineering") return workspace === "hub" ? "admin" : "engineer";
  return "member";
}

const CopyButton: React.FC<{ text: string; label: string; onCopied: () => void }> = ({
  text,
  label,
  onCopied,
}) => {
  const [copied, setCopied] = useState(false);
  return (
    <button
      type="button"
      className="btn btn-secondary btn-xs"
      onClick={() => {
        void copyToClipboard(text).then((ok) => {
          if (!ok) return;
          setCopied(true);
          window.setTimeout(() => setCopied(false), 2000);
          onCopied();
        });
      }}
    >
      <CopyIcon size={13} />
      <span>{copied ? "Copied" : label}</span>
    </button>
  );
};

export const GuidesView: React.FC<GuidesViewProps> = ({
  audience,
  workspace,
  showCommands: forceCommands,
  onNotify,
}) => {
  const [pathId, setPathId] = useState(() => defaultPathId(workspace, audience));
  const [guideId, setGuideId] = useState("claude");
  const path = SETUP_PATHS.find((item) => item.id === pathId) ?? SETUP_PATHS[0];
  const guide = AGENT_GUIDES.find((item) => item.id === guideId) ?? AGENT_GUIDES[0];
  const showCommands = forceCommands ?? audience === "engineering";
  // A companion shows commands for the address it is on. A hub's guides are for the laptops.
  const address = workspace === "hub" ? DEFAULT_ADDRESS : servedAddress();
  const local = (text: string) => forAddress(text, address);

  return (
    <div className="guides-layout">
      <section className="operator-intro">
        <div>
          <h1 className="page-title">Setup guides</h1>
          <p className="page-subtitle">
            Pick the seat that matches you, then connect your agent. Every guide has a prompt you
            can paste into your coding agent so it does the setup for you.
          </p>
        </div>
      </section>

      <h2 className="guides-section-title">Who are you?</h2>
      <div className="guides-picker guides-picker-paths" role="tablist" aria-label="Who are you?">
        {SETUP_PATHS.map((item) => (
          <button
            key={item.id}
            type="button"
            role="tab"
            aria-selected={item.id === path.id}
            className={`guides-picker-card ${item.id === path.id ? "active" : ""}`}
            onClick={() => setPathId(item.id)}
          >
            <span className="guides-picker-title">{item.title}</span>
            <span className="guides-picker-audience">{item.audience}</span>
          </button>
        ))}
      </div>

      <article className="panel-card guides-detail" aria-labelledby="path-title">
        <div className="panel-header">
          <div>
            <h2 id="path-title" className="panel-title">
              {path.title}
            </h2>
            <p className="page-subtitle">{path.audience}</p>
          </div>
        </div>
        <div className="guides-body">
          <p>{path.summary}</p>
          <ol className="guides-steps">
            {path.steps.map((step, index) => (
              <li key={step.title}>
                <div className="guides-step-index">{index + 1}</div>
                <div>
                  <h3>{step.title}</h3>
                  <p>{local(step.detail)}</p>
                  {step.command && (
                    <pre className="guides-command">
                      <code>{local(step.command)}</code>
                    </pre>
                  )}
                </div>
              </li>
            ))}
          </ol>
          <div className="guides-handoff">
            <div className="guides-handoff-header">
              <div>
                <h3>Hand this to your agent</h3>
                <p>
                  Paste it into Claude Code, Codex, Grok or any coding agent that can run commands
                  on your computer. It asks before it installs anything or edits a settings file.
                </p>
              </div>
              <CopyButton
                text={path.agentPrompt}
                label="Copy prompt"
                onCopied={() => onNotify("Prompt copied. Paste it into your coding agent.", "success")}
              />
            </div>
            <details>
              <summary>Read the prompt first</summary>
              <pre className="guides-command guides-prompt">
                <code>{path.agentPrompt}</code>
              </pre>
            </details>
          </div>
          <p className="guides-doc-link">
            The full guide is <code>{path.doc}</code> in the FailureMode repository.
          </p>
        </div>
      </article>

      <h2 className="guides-section-title">Connect an agent</h2>
      <div className="guides-picker" role="tablist" aria-label="Connect an agent">
        {AGENT_GUIDES.map((item) => (
          <button
            key={item.id}
            type="button"
            role="tab"
            aria-selected={item.id === guide.id}
            className={`guides-picker-card ${item.id === guide.id ? "active" : ""}`}
            onClick={() => setGuideId(item.id)}
          >
            <span className="guides-picker-title">{item.title}</span>
            <span className="guides-picker-audience">{item.audience}</span>
          </button>
        ))}
      </div>

      <article className="panel-card guides-detail" aria-labelledby="guide-title">
        <div className="panel-header">
          <div>
            <h2 id="guide-title" className="panel-title">
              {guide.title}
            </h2>
            <p className="page-subtitle">{guide.audience}</p>
          </div>
        </div>
        <div className="guides-body">
          <p>{guide.summary}</p>
          <ol className="guides-steps">
            {guide.steps.map((step, index) => (
              <li key={step.title}>
                <div className="guides-step-index">{index + 1}</div>
                <div>
                  <h3>{step.title}</h3>
                  <p>{local(step.detail)}</p>
                  {showCommands && step.command && (
                    <pre className="guides-command">
                      <code>{local(step.command)}</code>
                    </pre>
                  )}
                </div>
              </li>
            ))}
          </ol>
          <div className="guides-after">
            <h3>How you use it</h3>
            <p>{guide.after}</p>
          </div>
        </div>
      </article>
    </div>
  );
};
