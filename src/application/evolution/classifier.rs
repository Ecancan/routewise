//! Acceptance classifier over plain user text (TR + EN keyword heuristics). No I/O.

use regex::Regex;
use std::collections::HashSet;
use std::sync::OnceLock;

pub const RUBRIC_VERSION: &str = "v1";
pub const LIVE_RUBRIC_VERSION: &str = "live-v1";

#[derive(Debug, Clone, PartialEq)]
pub struct ClassificationResult {
    pub label: &'static str,
    pub positive_reasoning: bool,
    pub reason_code: &'static str,
}

const QUOTE_PREFIXES: [&str; 5] = ["> ", ">", "quote:", "alinti:", "alıntı:"];
const EXCLUDED_MARKERS: [&str; 6] = [
    "[tool_result",
    "<tool_result",
    "[history]",
    "[compacted",
    "[self_praise",
    "[assistant_self_note",
];

fn is_excluded(msg: &str) -> bool {
    let lowered = msg.trim().to_lowercase();
    lowered.is_empty()
        || QUOTE_PREFIXES.iter().any(|p| lowered.starts_with(p))
        || EXCLUDED_MARKERS.iter().any(|m| lowered.starts_with(m))
}

struct Sets {
    accept: Vec<Regex>,
    praise: Vec<Regex>,
    reject: Vec<Regex>,
    cont: Vec<Regex>,
    ambiguous: Vec<Regex>,
}

fn compile(list: &[&str]) -> Vec<Regex> {
    list.iter()
        .map(|p| Regex::new(&format!("(?i){}", p)).expect("classifier regex"))
        .collect()
}

fn sets() -> &'static Sets {
    static S: OnceLock<Sets> = OnceLock::new();
    S.get_or_init(|| Sets {
        accept: compile(&[
            r"\bthanks?\b",
            r"\bthank you\b",
            r"\bthat works\b",
            r"\bthat'?s correct\b",
            r"\blooks good\b",
            r"\block?s great\b",
            r"\blgtm\b",
            r"\bperfect\b",
            r"\bexactly what i needed\b",
            r"\bthis is correct\b",
            r"\bworks great\b",
            r"\bnailed it\b",
            r"te+şekkür",
            r"\bsa[ğg]ol\b",
            r"harika oldu",
            r"bu doğru",
            r"tam istediğim",
            r"\bçalıştı\b",
            r"\bmükemmel\b",
            r"tam olmuş",
            r"\beline sağlık\b",
        ]),
        praise: compile(&[
            r"good reasoning",
            r"nice approach",
            r"makes sense",
            r"sound logic",
            r"smart approach",
            r"good thinking",
            r"well reasoned",
            r"mantıklı",
            r"mantikli",
            r"güzel yaklaşım",
            r"mantığın doğru",
            r"düşünce tarzın iyi",
        ]),
        reject: compile(&[
            r"\bwrong\b",
            r"\bthat'?s broken\b",
            r"\bdoesn'?t work\b",
            r"\bfix this\b",
            r"\bredo\b",
            r"\bincorrect\b",
            r"\bnot right\b",
            r"\bthat'?s not it\b",
            r"\bthis is broken\b",
            r"\bplease redo\b",
            r"\bthat'?s not what i asked\b",
            r"yanlış",
            r"yanlis",
            r"hata var",
            r"çalışmıyor",
            r"calismiyor",
            r"\bdüzelt\b",
            r"\bduzelt\b",
            r"bu olmadı",
            r"yeniden yap",
            r"\bbozuk\b",
        ]),
        cont: compile(&[
            r"\bcontinue\b",
            r"\bgo ahead\b",
            r"\bkeep going\b",
            r"\bproceed\b",
            r"\bdevam\b",
        ]),
        ambiguous: compile(&[
            r"which (one|answer)\b",
            r"\bthat one\b.*\?",
            r"hangisi",
            r"hangi cevap",
            r"hangi yanıt",
        ]),
    })
}

fn any(patterns: &[Regex], text: &str) -> bool {
    patterns.iter().any(|p| p.is_match(text))
}

fn classify_message(msg: &str) -> &'static str {
    let s = sets();
    if any(&s.ambiguous, msg) {
        return "ambiguous";
    }
    let reject = any(&s.reject, msg);
    let praise = any(&s.praise, msg);
    if reject && praise {
        return "reasoning_praise_and_reject";
    }
    if reject {
        return "reject";
    }
    if praise {
        return "reasoning_praise";
    }
    if any(&s.accept, msg) {
        return "accept";
    }
    if any(&s.cont, msg) {
        return "continue";
    }
    "neutral"
}

/// Classify the ORIGINAL delivered answer from the user messages that followed it.
pub fn classify_first_answer(messages: &[&str]) -> ClassificationResult {
    let non_empty: Vec<&str> = messages
        .iter()
        .copied()
        .filter(|m| !m.trim().is_empty())
        .collect();
    if non_empty.is_empty() {
        return ClassificationResult {
            label: "unknown",
            positive_reasoning: false,
            reason_code: "silence_no_followup",
        };
    }
    let mut label = "unknown";
    let mut reason = "no_unambiguous_signal";
    let mut positive = false;
    let mut locked = false;
    let mut seen = HashSet::new();
    let mut considered = false;
    for raw in non_empty {
        let msg = raw.trim();
        if is_excluded(msg) || !seen.insert(msg.to_string()) {
            continue;
        }
        considered = true;
        match classify_message(msg) {
            "ambiguous" => {
                return ClassificationResult {
                    label: "abstain",
                    positive_reasoning: positive,
                    reason_code: "ambiguous_reference",
                }
            }
            "reasoning_praise_and_reject" => {
                positive = true;
                label = "rejected_rework";
                reason = "reasoning_praised_but_result_rejected";
                locked = true;
            }
            "reject" => {
                label = "rejected_rework";
                reason = "explicit_correction_requested";
                locked = true;
            }
            "reasoning_praise" => positive = true,
            "accept" if !locked => {
                label = "accepted";
                reason = "explicit_unambiguous_endorsement";
            }
            _ => {}
        }
    }
    if !considered {
        return ClassificationResult {
            label: "unknown",
            positive_reasoning: positive,
            reason_code: "no_admissible_signal",
        };
    }
    ClassificationResult {
        label,
        positive_reasoning: positive,
        reason_code: reason,
    }
}

/// label -> credit toward the previous turn's acceptance; None = no verdict.
pub fn reaction_credit(label: &str) -> Option<f64> {
    match label {
        "accepted" => Some(1.0),
        "weak_accept" => Some(0.5),
        "rejected" => Some(0.0),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Reaction {
    pub label: &'static str,
    pub positive_reasoning: bool,
    pub reason_code: &'static str,
    pub new_task: bool,
}

/// Label the PREVIOUS delivered turn from the user's next message alone.
pub fn classify_reaction(message: &str) -> Option<Reaction> {
    let msg = message.trim();
    if is_excluded(msg) {
        return None;
    }
    let r = |label, positive_reasoning, reason_code, new_task| {
        Some(Reaction {
            label,
            positive_reasoning,
            reason_code,
            new_task,
        })
    };
    match classify_message(msg) {
        "ambiguous" => r("abstain", false, "ambiguous_reference", false),
        "reasoning_praise_and_reject" => r(
            "rejected",
            true,
            "reasoning_praised_but_result_rejected",
            false,
        ),
        "reject" => r("rejected", false, "explicit_correction_requested", false),
        "accept" => r("accepted", false, "explicit_endorsement", true),
        "reasoning_praise" => r("accepted", true, "explicit_endorsement", true),
        "continue" => r("continued", false, "continue_same_task", false),
        _ => r("weak_accept", false, "moved_on_without_complaint", true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turkish_reasoning_praise_and_reject() {
        let r = classify_first_answer(&["mantikli ama yanlis"]);
        assert_eq!(r.label, "rejected_rework");
        assert!(r.positive_reasoning);
    }

    #[test]
    fn correction_locks_first_pass() {
        assert_eq!(
            classify_first_answer(&["yanlış", "teşekkürler"]).label,
            "rejected_rework"
        );
        assert_eq!(
            classify_first_answer(&["thanks, perfect"]).label,
            "accepted"
        );
        assert_eq!(
            classify_first_answer(&["> quoted"]).reason_code,
            "no_admissible_signal"
        );
    }

    #[test]
    fn reactions() {
        assert_eq!(classify_reaction("devam").unwrap().label, "continued");
        assert_eq!(
            classify_reaction("now write a poem").unwrap().label,
            "weak_accept"
        );
        assert_eq!(classify_reaction("hangisi?").unwrap().label, "abstain");
        assert!(classify_reaction("   ").is_none());
    }
}
