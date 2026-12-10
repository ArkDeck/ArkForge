//! How an action ended.
//!
//! Core vocabulary, because a Provider produces a disposition and an authority
//! consumes one, and neither crate may depend on the other (architecture.md
//! 4.3). Two copies of a four-variant enum on either side of that boundary is
//! how the two spellings drift.

/// How an action ended.
///
/// `exit 0` is not a variant, because a zero exit is not a disposition
/// (architecture.md 12.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ActionDisposition {
    /// The action's own semantic success marker was observed.
    SemanticSuccess,
    /// The action provably did not take effect.
    ConfirmedNoEffect,
    /// The action provably failed after taking effect.
    ConfirmedPartialEffect,
    /// Whether the effect happened is unknown. Never replay
    /// (architecture.md 14.1).
    OutcomeUnknown,
}

crate::string_enum!(cbor ActionDisposition {
    SemanticSuccess => "semanticSuccess",
    ConfirmedNoEffect => "confirmedNoEffect",
    ConfirmedPartialEffect => "confirmedPartialEffect",
    OutcomeUnknown => "outcomeUnknown",
});

impl ActionDisposition {
    /// Whether this outcome permits any further dispatch of the same action.
    pub fn permits_redispatch(self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_disposition_permits_a_redispatch() {
        for disposition in [
            ActionDisposition::SemanticSuccess,
            ActionDisposition::ConfirmedNoEffect,
            ActionDisposition::ConfirmedPartialEffect,
            ActionDisposition::OutcomeUnknown,
        ] {
            assert!(!disposition.permits_redispatch(), "{disposition:?}");
        }
    }
}
