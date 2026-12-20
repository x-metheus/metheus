//! Shared, non-secret state for the B3 operation dispatch contract.

use std::fmt;
use uuid::Uuid;

use crate::execution_target::BOT_COMPUTER;

/// The ordered phases of one admitted operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    /// Structured target, permission, takeover and schedule checks passed.
    Eligible,
    /// Vault metadata was eligible for the selected recipient.
    VaultEligible,
    /// Approval was either unnecessary or granted for this operation.
    Approved,
    /// The operation was handed to exactly one execution target.
    Executing,
    /// The target result was trusted and derived work was cleaned up.
    Settled,
    /// The effect or cleanup result cannot establish what happened.
    OutcomeUnknown,
}

/// Cleanup status retained with the operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Cleanup {
    Pending,
    Complete,
    Unknown,
}

/// Why a target could not be admitted to the dispatch contract.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AdmitError {
    InvalidTarget,
}

impl fmt::Display for AdmitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("execution target must be bot_computer or a stable Target Device ID")
    }
}

impl std::error::Error for AdmitError {}

/// Why a dispatch transition was rejected.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransitionError {
    WrongPhase,
    OutcomeUnknown,
    RetryForbidden,
}

impl fmt::Display for TransitionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::WrongPhase => "operation dispatch phase transition is out of order",
            Self::OutcomeUnknown => "operation outcome is unknown and requires verification",
            Self::RetryForbidden => "an operation with an unknown outcome cannot be replayed",
        })
    }
}

impl std::error::Error for TransitionError {}

/// Non-secret identity and lifecycle state shared by every execution target.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DispatchContract {
    operation_id: Uuid,
    target: String,
    authorization_revision: Option<i64>,
    attempt: u32,
    phase: Phase,
    cleanup: Cleanup,
}

impl DispatchContract {
    /// Admit one operation after structured eligibility has passed.
    #[must_use = "retain the dispatch contract or handle the admission error"]
    pub fn admit(operation_id: Uuid, target: impl Into<String>) -> Result<Self, AdmitError> {
        let target = target.into();
        let valid = target.eq_ignore_ascii_case(BOT_COMPUTER) || Uuid::parse_str(&target).is_ok();
        if !valid {
            return Err(AdmitError::InvalidTarget);
        }
        Ok(Self {
            operation_id,
            target,
            authorization_revision: None,
            attempt: 1,
            phase: Phase::Eligible,
            cleanup: Cleanup::Pending,
        })
    }

    pub fn operation_id(&self) -> Uuid {
        self.operation_id
    }

    pub fn target(&self) -> &str {
        &self.target
    }

    pub fn authorization_revision(&self) -> Option<i64> {
        self.authorization_revision
    }

    pub fn attempt(&self) -> u32 {
        self.attempt
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn cleanup(&self) -> Cleanup {
        self.cleanup
    }

    /// Pass the non-secret Vault eligibility seam.
    pub fn vault_eligible(&mut self) -> Result<(), TransitionError> {
        self.transition(Phase::Eligible, Phase::VaultEligible)
    }

    /// Record the authorization revision used for this exact operation.
    pub fn approve(&mut self, revision: Option<i64>) -> Result<(), TransitionError> {
        if self.phase != Phase::VaultEligible {
            return Err(TransitionError::WrongPhase);
        }
        self.authorization_revision = revision;
        self.phase = Phase::Approved;
        Ok(())
    }

    /// Hand the operation to its already selected target once.
    pub fn begin_execution(&mut self) -> Result<(), TransitionError> {
        self.transition(Phase::Approved, Phase::Executing)
    }

    /// Settle a trusted result after cleanup completed.
    pub fn settle(&mut self) -> Result<(), TransitionError> {
        if self.phase != Phase::Executing || self.cleanup != Cleanup::Complete {
            return Err(TransitionError::WrongPhase);
        }
        self.phase = Phase::Settled;
        Ok(())
    }

    /// Record a missing receipt or unconfirmed cleanup without permitting replay.
    pub fn outcome_unknown(&mut self) -> Result<(), TransitionError> {
        if !matches!(self.phase, Phase::Executing | Phase::Approved) {
            return Err(TransitionError::WrongPhase);
        }
        self.cleanup = Cleanup::Unknown;
        self.phase = Phase::OutcomeUnknown;
        Ok(())
    }

    /// Record cleanup after execution, while preserving the original target and attempt.
    pub fn cleanup_complete(&mut self) -> Result<(), TransitionError> {
        if self.phase != Phase::Executing {
            return Err(TransitionError::WrongPhase);
        }
        self.cleanup = Cleanup::Complete;
        Ok(())
    }

    /// Reject every attempt to replay this operation after an unknown outcome.
    pub fn retry(&self) -> Result<(), TransitionError> {
        if self.phase == Phase::OutcomeUnknown {
            Err(TransitionError::RetryForbidden)
        } else {
            Err(TransitionError::WrongPhase)
        }
    }

    fn transition(&mut self, from: Phase, to: Phase) -> Result<(), TransitionError> {
        if self.phase != from {
            return Err(if self.phase == Phase::OutcomeUnknown {
                TransitionError::OutcomeUnknown
            } else {
                TransitionError::WrongPhase
            });
        }
        self.phase = to;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{Cleanup, DispatchContract, Phase, TransitionError};
    use uuid::Uuid;

    #[test]
    fn dispatch_contract_rejects_retired_and_unknown_targets() {
        let id = Uuid::from_u128(6);
        assert!(DispatchContract::admit(id, "host").is_err());
        assert!(DispatchContract::admit(id, "bot-computer").is_err());
        assert!(DispatchContract::admit(id, "Laptop").is_err());
        assert!(DispatchContract::admit(id, Uuid::from_u128(8).to_string()).is_ok());
    }

    #[test]
    fn dispatch_contract_requires_the_shared_stage_order() {
        let id = Uuid::from_u128(7);
        let mut contract = DispatchContract::admit(id, "bot_computer").unwrap();
        assert_eq!(contract.operation_id(), id);
        assert_eq!(contract.target(), "bot_computer");
        assert_eq!(contract.attempt(), 1);
        assert_eq!(contract.phase(), Phase::Eligible);
        assert_eq!(contract.cleanup(), Cleanup::Pending);
        assert_eq!(contract.begin_execution(), Err(TransitionError::WrongPhase));

        contract.vault_eligible().unwrap();
        contract.approve(Some(42)).unwrap();
        assert_eq!(contract.authorization_revision(), Some(42));
        contract.begin_execution().unwrap();
        contract.cleanup_complete().unwrap();
        contract.settle().unwrap();
        assert_eq!(contract.phase(), Phase::Settled);
    }

    #[test]
    fn unknown_outcome_cannot_change_target_authorization_or_replay() {
        let id = Uuid::from_u128(9);
        let mut contract = DispatchContract::admit(id, "bot_computer").unwrap();
        contract.vault_eligible().unwrap();
        contract.approve(Some(11)).unwrap();
        contract.begin_execution().unwrap();
        contract.outcome_unknown().unwrap();
        assert_eq!(contract.phase(), Phase::OutcomeUnknown);
        assert_eq!(contract.cleanup(), Cleanup::Unknown);
        assert_eq!(contract.target(), "bot_computer");
        assert_eq!(contract.authorization_revision(), Some(11));
        assert_eq!(contract.attempt(), 1);
        assert_eq!(contract.retry(), Err(TransitionError::RetryForbidden));
    }
}
