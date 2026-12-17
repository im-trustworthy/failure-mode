//! The ordinary ways a person writes each kind of rule, and which check takes each one.
//!
//! `tests/fixtures/rule_phrasings.txt` is the table. Every phrasing must be taken by the
//! check for its kind, and every look-alike must be left alone: a rule with a condition
//! or a negation is not one the built-in checker can judge.

use std::collections::BTreeMap;

use fm_core::{ContractInvariants, MissionContract};

const PHRASINGS: &str = include_str!("fixtures/rule_phrasings.txt");

fn contract() -> MissionContract {
    MissionContract {
        agent_id: "lead-finder".to_string(),
        department: "local".to_string(),
        invariants: ContractInvariants {
            min_output_count: Some(20),
            max_output_count: Some(50),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn table() -> Vec<(String, String)> {
    PHRASINGS
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let (kind, rule) = line.split_once(": ").expect("kind: rule");
            (kind.to_string(), rule.to_string())
        })
        .collect()
}

#[test]
fn every_ordinary_phrasing_is_taken_by_the_check_for_its_kind() {
    let contract = contract();
    let mut taken: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    let mut wrong = Vec::new();
    for (kind, rule) in table() {
        let got = fm_critic::offline_check_for_rule(&rule, Some(&contract)).unwrap_or("none");
        let entry = taken.entry(kind.clone()).or_default();
        entry.1 += 1;
        if got == kind {
            entry.0 += 1;
        } else {
            wrong.push(format!("  `{rule}` must be {kind}, and is {got}"));
        }
    }
    for (kind, (right, all)) in &taken {
        println!("{kind}: {right} of {all}");
        if kind != "none" {
            assert!(*all >= 12, "{kind} has only {all} phrasings");
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}
