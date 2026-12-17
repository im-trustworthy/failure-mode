//! The number of results a contract's count limits are compared with.

use fm_core::{
    output_count_is_stand_in, read_run_answer_list, run_answer_name, run_answer_text,
    stated_total_in_prose, AnswerRead, MissionContract, NoAnswerList, RedactedRun,
};

use crate::disclosure::infer_output_item_count;

/// Where the count compared with a contract's limits came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitCountSource {
    /// The run reported its own count, or its final output is a structured list.
    Run,
    /// The items were read from a list in the agent's text answer.
    AnswerText,
    /// The one total an answer written as prose states: "I found 14 accounts".
    StatedTotal,
    /// The size of the last list an outside tool returned, used when the answer is text
    /// with no list to read.
    LastToolResult,
    /// The run gives no count.
    Nothing,
}

/// The count a contract's `min_output_count` and `max_output_count` are compared with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LimitCount {
    /// The number of results, when the run gives one whole number.
    pub exact: Option<u64>,
    /// The number of items the answer lists, when it says there are more and gives no
    /// total. Enough to pass a minimum or break a maximum, and nothing else.
    pub at_least: Option<u64>,
    pub source: LimitCountSource,
    /// What was read from a text answer, for example
    /// `read 6 items from a table in the agent's closing message`.
    pub basis: Option<String>,
}

impl LimitCount {
    /// Whether a minimum of `min` can be judged on this count.
    pub fn judges_minimum(&self, min: u64) -> bool {
        self.exact.is_some() || self.at_least.map(|seen| seen >= min).unwrap_or(false)
    }

    /// Whether a maximum of `max` can be judged on this count.
    pub fn judges_maximum(&self, max: u64) -> bool {
        self.exact.is_some() || self.at_least.map(|seen| seen > max).unwrap_or(false)
    }

    /// The count, when it is known to be under `min`.
    pub fn below_minimum(&self, min: u64) -> Option<u64> {
        self.exact.filter(|count| *count < min)
    }

    /// The count, when it is known to be over `max`. With a list the answer calls partial
    /// this is the number of items listed, and the true count is higher still.
    pub fn above_maximum(&self, max: u64) -> Option<u64> {
        self.exact.or(self.at_least).filter(|count| *count > max)
    }
}

/// Works out the count a contract's limits are compared with.
///
/// A count the run reported itself, or the length of a structured final output, is used as
/// it is. When the answer is text, the items are read from the list in it: a full list
/// gives its length, a partial list with one stated total gives the total, and a partial
/// list with no total gives a lower bound. Only when the text holds no list to read does
/// the count fall back to the size of the last tool result.
pub fn contract_limit_count(run: &RedactedRun, contract: Option<&MissionContract>) -> LimitCount {
    limit_count_from_read(run, read_run_answer_list(run, contract).as_ref())
}

/// The same as [`contract_limit_count`], for a caller that has already read the run's text
/// answer with `fm_core::read_run_answer_list`.
pub fn limit_count_from_read(run: &RedactedRun, read: Option<&AnswerRead>) -> LimitCount {
    let reported = infer_output_item_count(run);
    let stand_in = reported.is_some() && output_count_is_stand_in(run);

    if reported.is_none() || stand_in {
        if let Some(AnswerRead::List(list)) = read {
            let listed = list.listed() as u64;
            let (exact, at_least) = match (list.partial, list.stated_total) {
                (false, _) => (Some(listed), None),
                (true, Some(total)) => (Some(total), None),
                (true, None) => (None, Some(listed)),
            };
            return LimitCount {
                exact,
                at_least,
                source: LimitCountSource::AnswerText,
                basis: Some(list.describe(run_answer_name(run))),
            };
        }
        // An answer in prose that states one total of what it found.
        if let Some(AnswerRead::Nothing(NoAnswerList::Prose)) = read {
            let total = run_answer_text(run).as_deref().and_then(stated_total_in_prose);
            if let Some(total) = total {
                return LimitCount {
                    exact: Some(total),
                    at_least: None,
                    source: LimitCountSource::StatedTotal,
                    basis: Some(format!(
                        "read the total of {total} that {} states",
                        run_answer_name(run)
                    )),
                };
            }
        }
    }

    LimitCount {
        exact: reported,
        at_least: None,
        source: match (reported, stand_in) {
            (None, _) => LimitCountSource::Nothing,
            (Some(_), true) => LimitCountSource::LastToolResult,
            (Some(_), false) => LimitCountSource::Run,
        },
        // The stand-in count is not the answer's own, so the finding says where it is from.
        basis: reported.filter(|_| stand_in).map(|count| {
            format!(
                "counted the {count} {} in the last outside tool result, because {} gives no list of its results and no one total",
                if count == 1 { "item" } else { "items" },
                run_answer_name(run)
            )
        }),
    }
}
