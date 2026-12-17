import React from "react";
import type { RunLabelKind } from "../utils/verdictLabel";
import {
  AlertOctagonIcon,
  AlertTriangleIcon,
  CheckCircleIcon,
  MinusCircleIcon,
} from "./Icons";

/** The style class for a label. A run with nothing to check gets its own, quieter one. */
export function verdictClass(kind: RunLabelKind): string {
  switch (kind) {
    case "verified":
      return "verdict-healthy";
    case "nothing_to_check":
      return "verdict-nothing_to_check";
    case "needs_review":
      return "verdict-caveat";
    case "silent_failure":
      return "verdict-silent_failure";
  }
}

export const VerdictIcon: React.FC<{ kind: RunLabelKind; size?: number; className?: string }> = ({
  kind,
  size = 14,
  className,
}) => {
  switch (kind) {
    case "verified":
      return <CheckCircleIcon size={size} className={className} />;
    case "nothing_to_check":
      return <MinusCircleIcon size={size} className={className} />;
    case "needs_review":
      return <AlertTriangleIcon size={size} className={className} />;
    case "silent_failure":
      return <AlertOctagonIcon size={size} className={className} />;
  }
};
