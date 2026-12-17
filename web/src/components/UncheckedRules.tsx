import React, { useId, useState } from "react";

interface DisclosureProps {
  label: string;
  openLabel?: string;
  className?: string;
  testId?: string;
  children: React.ReactNode;
}

/** A small control that shows or hides what follows it. Closed until it is pressed. */
export const Disclosure: React.FC<DisclosureProps> = ({
  label,
  openLabel,
  className,
  testId,
  children,
}) => {
  const [open, setOpen] = useState(false);
  const id = useId();
  return (
    <div className={`disclosure${className ? ` ${className}` : ""}`} data-testid={testId}>
      <button
        type="button"
        className="disclosure-toggle"
        aria-expanded={open}
        aria-controls={id}
        onClick={() => setOpen((value) => !value)}
      >
        <span className="disclosure-caret" aria-hidden="true">
          {open ? "▾" : "▸"}
        </span>
        <span className="disclosure-label">{open && openLabel ? openLabel : label}</span>
      </button>
      {open && (
        <div id={id} className="disclosure-body">
          {children}
        </div>
      )}
    </div>
  );
};

/** Why a rule can go unchecked: the same words wherever rules are listed as not checked. */
export const WhyRulesNotChecked: React.FC<{ help: string }> = ({ help }) => (
  <Disclosure label="Why a rule is not checked" testId="why-rules-not-checked">
    <p className="rules-not-checked-help">{help}</p>
  </Disclosure>
);

interface UncheckedRulesProps {
  rules: string[];
  reasons: Record<string, string>;
  /** True when the impact sentence above already names every rule with its reason. */
  namedAbove: boolean;
  help: string;
}

/**
 * Under the impact on a run card. When the impact only counts the rules that were not
 * checked, a control opens them one per row with the reason; the general explanation sits
 * at the foot of that list. When the impact names them, only the explanation is offered.
 */
export const UncheckedRules: React.FC<UncheckedRulesProps> = ({
  rules,
  reasons,
  namedAbove,
  help,
}) => {
  if (rules.length === 0) return null;
  if (namedAbove) {
    return (
      <div className="rules-not-checked" data-testid="rules-not-checked">
        <WhyRulesNotChecked help={help} />
      </div>
    );
  }
  return (
    <div className="rules-not-checked" data-testid="rules-not-checked">
      <Disclosure label="Show the rules" openLabel="Hide the rules" testId="show-the-rules">
        <ul className="unchecked-rule-list">
          {rules.map((rule) => (
            <li key={rule} className="unchecked-rule">
              <span className="unchecked-rule-name">{rule}</span>
              {reasons[rule] && <span className="unchecked-rule-reason">{reasons[rule]}</span>}
            </li>
          ))}
        </ul>
        <WhyRulesNotChecked help={help} />
      </Disclosure>
    </div>
  );
};
