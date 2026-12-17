import React from "react";
import { safeJsonStringify, splitRedactedTokens } from "../utils/format";

interface RedactedJsonProps {
  value: unknown;
  className?: string;
}

export const RedactedJson: React.FC<RedactedJsonProps> = ({ value, className }) => {
  const formatted = safeJsonStringify(value);
  const segments = splitRedactedTokens(formatted);

  return (
    <pre className={className ? `code-block ${className}` : "code-block"}>
      {segments.map((seg, idx) =>
        seg.isNotStored ? (
          <span key={idx} className="not-stored-note" title="FailureMode did not store this">
            {seg.text}
          </span>
        ) : seg.isRedacted ? (
          <span key={idx} className="redacted-token" title="Scrubbed by FailureMode redaction pipeline">
            {seg.text}
          </span>
        ) : (
          <React.Fragment key={idx}>{seg.text}</React.Fragment>
        ),
      )}
    </pre>
  );
};
