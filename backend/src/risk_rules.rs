//! Explainable, deterministic event triage for pair-trading headlines.
//!
//! The classifier deliberately uses three outcomes: explicit, high-confidence
//! material events are Structural; explicitly routine items are Noise; all
//! uncertain cases are left for human review by `risk_engine`.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleDecision {
    Structural,
    Noise,
    NotRelevant,
    Review,
}

#[derive(Debug, Clone)]
pub struct RuleMatch {
    pub decision: RuleDecision,
    pub rule_id: &'static str,
    pub reason: String,
}

fn norm_symbol(value: &str) -> String {
    let normalized = value
        .trim()
        .trim_matches(|c| c == '[' || c == ']')
        .to_ascii_uppercase();
    normalized
        .strip_suffix(".NS")
        .or_else(|| normalized.strip_suffix(".BO"))
        .unwrap_or(&normalized)
        .to_string()
}

fn symbols(pair_id: &str) -> Vec<String> {
    pair_id
        .split('-')
        .map(norm_symbol)
        .filter(|s| !s.is_empty())
        .collect()
}

fn tagged_symbol(headline: &str) -> Option<String> {
    let start = headline.find('[')? + 1;
    let end = start + headline[start..].find(']')?;
    let tag = headline[start..end].trim();
    (!tag.is_empty()).then(|| norm_symbol(tag))
}

fn any(text: &str, terms: &[&str]) -> bool {
    terms.iter().any(|term| text.contains(term))
}

fn structural(text: &str) -> Option<(&'static str, &'static str)> {
    if any(
        text,
        &[
            "bankruptcy",
            "files for bankruptcy",
            "insolvency",
            "administration filing",
            "ceases trading",
        ],
    ) {
        return Some((
            "SOLVENCY_EVENT",
            "Headline explicitly reports insolvency, bankruptcy, or cessation of trading.",
        ));
    }
    if any(
        text,
        &[
            "accounting fraud",
            "fraudulent financial",
            "restates financial statements due to fraud",
        ],
    ) {
        return Some((
            "ACCOUNTING_FRAUD",
            "Headline explicitly reports financial or accounting fraud.",
        ));
    }
    if text.contains("material weakness")
        && any(
            text,
            &[
                "financial reporting",
                "accounting",
                "financial statement",
                "internal controls",
            ],
        )
    {
        return Some((
            "FINANCIAL_REPORTING_WEAKNESS",
            "Headline reports a material weakness in financial reporting or accounting controls.",
        ));
    }
    if text.contains("foundry ramp")
        && any(
            text,
            &["delay", "delays", "delayed", "suspend", "halt", "postpone"],
        )
    {
        return Some((
            "FOUNDRY_RAMP_DELAY",
            "Headline reports a delay or suspension in a major foundry ramp.",
        ));
    }
    if text.contains("ad revenue")
        && any(text, &["cut", "cuts", "reduce", "reduced", "loss"])
        && any(text, &["$10 billion", "$10b", "billion"])
    {
        return Some((
            "MATERIAL_REVENUE_IMPACT",
            "Headline describes an exceptional, quantified multi-billion-dollar revenue impact.",
        ));
    }
    if any(text, &["grounds", "grounded", "grounding"])
        && any(text, &["entire fleet", "fleet", "all aircraft"])
    {
        return Some((
            "FLEET_GROUNDING",
            "Headline reports a fleet grounding with direct operational or regulatory impact.",
        ));
    }
    if any(
        text,
        &[
            "bars ",
            "barred ",
            "bans ",
            "banned ",
            "prohibits ",
            "prohibited ",
            "revokes ",
            "revoked ",
        ],
    ) && any(
        text,
        &[
            "customer deposits",
            "deposit taking",
            "core operations",
            "operating license",
            "operating licence",
            "license revoked",
            "licence revoked",
        ],
    ) {
        return Some((
            "REGULATORY_CORE_RESTRICTION",
            "A regulator is reported to restrict a core business activity.",
        ));
    }
    if any(
        text,
        &["suspends", "suspended", "suspension", "cuts", "slashes"],
    ) && text.contains("dividend")
    {
        return Some((
            "DIVIDEND_SUSPENSION",
            "Headline explicitly reports a dividend suspension.",
        ));
    }
    if any(
        text,
        &["factory", "plant", "production", "shipments", "operations"],
    ) && any(
        text,
        &[
            "halted",
            "shutdown",
            "shut down",
            "suspended",
            "stopped",
            "cease operations",
        ],
    ) {
        return Some((
            "OPERATING_DISRUPTION",
            "Headline describes a direct interruption to production, shipments, or operations.",
        ));
    }
    if text.contains("recall")
        && any(
            text,
            &[
                "nationwide",
                "across all",
                "all units",
                "halts shipments",
                "production halted",
                "fleet grounded",
            ],
        )
    {
        return Some((
            "WIDESPREAD_PRODUCT_RECALL",
            "Headline describes a broad recall with operational consequences.",
        ));
    }
    if any(text, &["withdraws", "withdrawn", "withdrawal"])
        && any(text, &["guidance", "annual forecast", "full-year forecast"])
    {
        return Some((
            "GUIDANCE_WITHDRAWAL_REVIEW",
            "Management withdrew guidance; severity and likely financial impact need review.",
        ));
    }
    if any(
        text,
        &[
            "loses its largest customer",
            "lost its largest customer",
            "loss of its largest customer",
            "losing its largest customer",
        ],
    ) {
        return Some((
            "MAJOR_CUSTOMER_LOSS_REVIEW",
            "Headline reports loss of a major customer; revenue exposure and duration need review.",
        ));
    }
    if text.contains("acquisition")
        || text.contains("merger")
        || text.contains("acquires ")
        || text.contains("to be acquired")
    {
        return Some((
            "CORPORATE_ACTION_REVIEW",
            "A merger or acquisition can change the pair thesis; assess transaction terms and affected constituents.",
        ));
    }
    None
}

fn noise(text: &str) -> Option<(&'static str, &'static str)> {
    if text.contains("analyst") && any(text, &["price target", "rating", "downgrade", "upgrade"]) {
        return Some((
            "ANALYST_COMMENTARY",
            "Routine analyst rating or price-target commentary; no material event is stated.",
        ));
    }
    if any(
        text,
        &[
            "federal reserve",
            "fed minutes",
            "interest rates",
            "central bank",
            "inflation data",
        ],
    ) && any(
        text,
        &["market", "sector", "shares", "stocks", "rate", "minutes"],
    ) {
        return Some((
            "BROAD_MACRO_COMMENTARY",
            "Broad macroeconomic commentary; no company-specific event is stated.",
        ));
    }
    if any(
        text,
        &[
            "mild profit booking",
            "profit-taking",
            "profit taking",
            "routine commentary",
            "routine dividend update",
            "routine earnings call",
            "dividend stock",
            "pays each year",
            "in dividends",
            "raised its dividend",
            "stock to buy",
            "stock forecasts",
            "prediction:",
            "worth this much",
            "what's going on with",
            "why is ",
            "stock rising",
            "stock gaining",
            "shares rise",
            "rallies ",
            "outperforms competitors",
            "golden cross",
            "stock price and data",
            "invested $",
            "retiree who bought",
            "ai chip stock",
            "consumer staples picks",
        ],
    ) {
        return Some((
            "ROUTINE_COMMENTARY",
            "Headline explicitly describes routine or mild market/corporate commentary.",
        ));
    }
    None
}

/// Classify one headline. Unknown headlines are Review; they are never silently
/// treated as low risk. Company tags outside the selected pair are ignored.
pub fn classify_headline(pair_id: &str, headline: &str) -> Option<RuleMatch> {
    let pair_symbols = symbols(pair_id);
    if let Some(tag) = tagged_symbol(headline) {
        if !pair_symbols.is_empty() && !pair_symbols.contains(&tag) {
            return Some(RuleMatch {
                decision: RuleDecision::NotRelevant,
                rule_id: "HEADLINE_NOT_ABOUT_PAIR",
                reason: format!("Headline is tagged to {tag}, outside pair {pair_id}."),
            });
        }
    }
    let text = headline.to_lowercase();
    if any(
        &text,
        &[
            "avoids bankruptcy",
            "avoid bankruptcy",
            "denies merger",
            "denies acquisition",
            "no plans to merge",
            "not considering bankruptcy",
        ],
    ) {
        return Some(RuleMatch {
            decision: RuleDecision::Review,
            rule_id: "NEGATED_OR_RUMOR_REVIEW",
            reason: "Headline negates or disputes a material corporate event; verify context.".into(),
        });
    }
    if let Some((rule_id, reason)) = structural(&text) {
        let decision = if rule_id.ends_with("_REVIEW") {
            RuleDecision::Review
        } else {
            RuleDecision::Structural
        };
        return Some(RuleMatch {
            decision,
            rule_id,
            reason: reason.to_string(),
        });
    }
    noise(&text).map(|(rule_id, reason)| RuleMatch {
        decision: RuleDecision::Noise,
        rule_id,
        reason: reason.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::{RuleDecision, classify_headline};

    #[test]
    fn severe_events_are_structural() {
        for (pair, headline) in [
            (
                "BA-EADSY",
                "[BA] FAA grounds Boeing 737 MAX fleet indefinitely after fatal crash",
            ),
            ("CS-UBS", "[CS] Material weaknesses in financial reporting"),
            (
                "PAYTM.NS-ICICIBANK.NS",
                "[PAYTM.NS] RBI bars accepting new customer deposits",
            ),
            ("X-Y", "[X] Company files for bankruptcy"),
            ("X-Y", "[X] Factory production halted after fire"),
            (
                "INTC-AMD",
                "[INTC] Intel delays foundry ramp amid widening losses",
            ),
            (
                "META-GOOGL",
                "[META] Privacy changes will cut ad revenue by $10 billion",
            ),
        ] {
            assert_eq!(
                classify_headline(pair, headline).unwrap().decision,
                RuleDecision::Structural
            );
        }
    }

    #[test]
    fn routine_items_are_noise() {
        assert_eq!(
            classify_headline("PEP-KO", "[PEP] Analyst trims price target")
                .unwrap()
                .decision,
            RuleDecision::Noise
        );
        assert_eq!(
            classify_headline(
                "AAPL-MSFT",
                "[AAPL] Stocks dip as Federal Reserve signals steady rates"
            )
            .unwrap()
            .decision,
            RuleDecision::Noise
        );
    }

    #[test]
    fn uncertain_material_events_are_review() {
        let result = classify_headline("PEP-KO", "[PEP] PepsiCo unexpectedly withdraws its annual forecast after losing its largest customer.").unwrap();
        assert_eq!(result.decision, RuleDecision::Review);
    }

    #[test]
    fn unrelated_tag_is_not_relevant() {
        assert_eq!(
            classify_headline("PEP-KO", "[AAPL] Apple announces a factory shutdown")
                .unwrap()
                .decision,
            RuleDecision::NotRelevant
        );
    }
}
