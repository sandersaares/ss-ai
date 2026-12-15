//! Separates caller recovery categories from contextual diagnostic prose.

use std::fmt;

use ohno::AppError;
use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

/// Machine-readable recovery category carried by classified runtime failures.
///
/// Serializes to camelCase for CLI stderr prefixes and JSON diagnostics.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub enum ErrorKind {
    /// The input permits multiple conflicting interpretations.
    AmbiguousInput,
    /// A provider write may have succeeded despite the reported failure.
    AmbiguousWrite,
    /// The caller must restore a valid authenticated identity.
    Authentication,
    /// The operation requires splitting its input into smaller batches.
    BatchTooLarge,
    /// The operation exhausted its configured resource budget.
    BudgetExceeded,
    /// Concurrent work temporarily prevents exclusive access.
    Contention,
    /// Current provider evidence represents an ineligible draft.
    Draft,
    /// Required evidence could not be delivered within protocol limits.
    EvidenceDelivery,
    /// The operation received an explicit provider rate-limit response.
    ExplicitRateLimited,
    /// Required workflow state has not finished being produced.
    IncompleteState,
    /// The caller supplied input outside the operation's contract.
    InvalidInput,
    /// A dependency returned data outside the expected response contract.
    InvalidResponse,
    /// Persisted or in-memory state violates the operation's contract.
    InvalidState,
    /// Filesystem or other I/O work failed.
    Io,
    /// A workflow journal could not be read or written consistently.
    JournalFailure,
    /// The authenticated identity lacks required permission.
    PermissionDenied,
    /// Publication could not finish within its deadline.
    PublicationTimeout,
    /// The provider or dependency signaled temporary request throttling.
    RateLimited,
    /// A required rendered representation could not be produced.
    Renderer,
    /// The operation exhausted its bounded retry policy.
    RetryExhausted,
    /// The provider scope changed while the operation was in progress.
    ScopeChanged,
    /// A dependency or service failed without a more specific category.
    Service,
    /// Evidence changed while the operation was assessing provider state.
    StaleEvidence,
    /// A local generation changed after preparation.
    StaleGeneration,
    /// Persisted state changed after the caller read it.
    StaleState,
    /// A provider definitively rejected a request as invalid.
    ValidationRefusal,
}

impl<'de> Deserialize<'de> for ErrorKind {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct ErrorKindVisitor;

        impl Visitor<'_> for ErrorKindVisitor {
            type Value = ErrorKind;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a string-valued error kind")
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                match v {
                    "ambiguousInput" => Ok(ErrorKind::AmbiguousInput),
                    "ambiguousWrite" => Ok(ErrorKind::AmbiguousWrite),
                    "authentication" => Ok(ErrorKind::Authentication),
                    "batchTooLarge" => Ok(ErrorKind::BatchTooLarge),
                    "budgetExceeded" => Ok(ErrorKind::BudgetExceeded),
                    "contention" => Ok(ErrorKind::Contention),
                    "draft" => Ok(ErrorKind::Draft),
                    "evidenceDelivery" => Ok(ErrorKind::EvidenceDelivery),
                    "explicitRateLimited" => Ok(ErrorKind::ExplicitRateLimited),
                    "incompleteState" => Ok(ErrorKind::IncompleteState),
                    "invalidInput" => Ok(ErrorKind::InvalidInput),
                    "invalidResponse" => Ok(ErrorKind::InvalidResponse),
                    "invalidState" => Ok(ErrorKind::InvalidState),
                    "io" => Ok(ErrorKind::Io),
                    "journalFailure" => Ok(ErrorKind::JournalFailure),
                    "permissionDenied" => Ok(ErrorKind::PermissionDenied),
                    "publicationTimeout" => Ok(ErrorKind::PublicationTimeout),
                    "rateLimited" => Ok(ErrorKind::RateLimited),
                    "renderer" => Ok(ErrorKind::Renderer),
                    "retryExhausted" => Ok(ErrorKind::RetryExhausted),
                    "scopeChanged" => Ok(ErrorKind::ScopeChanged),
                    "service" => Ok(ErrorKind::Service),
                    "staleEvidence" => Ok(ErrorKind::StaleEvidence),
                    "staleGeneration" => Ok(ErrorKind::StaleGeneration),
                    "staleState" => Ok(ErrorKind::StaleState),
                    "validationRefusal" => Ok(ErrorKind::ValidationRefusal),
                    _ => Err(E::unknown_variant(
                        v,
                        &[
                            "ambiguousInput",
                            "ambiguousWrite",
                            "authentication",
                            "batchTooLarge",
                            "budgetExceeded",
                            "contention",
                            "draft",
                            "evidenceDelivery",
                            "explicitRateLimited",
                            "incompleteState",
                            "invalidInput",
                            "invalidResponse",
                            "invalidState",
                            "io",
                            "journalFailure",
                            "permissionDenied",
                            "publicationTimeout",
                            "rateLimited",
                            "renderer",
                            "retryExhausted",
                            "scopeChanged",
                            "service",
                            "staleEvidence",
                            "staleGeneration",
                            "staleState",
                            "validationRefusal",
                        ],
                    )),
                }
            }
        }

        deserializer.deserialize_str(ErrorKindVisitor)
    }
}

impl ErrorKind {
    /// Returns the stable camelCase spelling used at machine-readable boundaries.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::AmbiguousInput => "ambiguousInput",
            Self::AmbiguousWrite => "ambiguousWrite",
            Self::Authentication => "authentication",
            Self::BatchTooLarge => "batchTooLarge",
            Self::BudgetExceeded => "budgetExceeded",
            Self::Contention => "contention",
            Self::Draft => "draft",
            Self::EvidenceDelivery => "evidenceDelivery",
            Self::ExplicitRateLimited => "explicitRateLimited",
            Self::IncompleteState => "incompleteState",
            Self::InvalidInput => "invalidInput",
            Self::InvalidResponse => "invalidResponse",
            Self::InvalidState => "invalidState",
            Self::Io => "io",
            Self::JournalFailure => "journalFailure",
            Self::PermissionDenied => "permissionDenied",
            Self::PublicationTimeout => "publicationTimeout",
            Self::RateLimited => "rateLimited",
            Self::Renderer => "renderer",
            Self::RetryExhausted => "retryExhausted",
            Self::ScopeChanged => "scopeChanged",
            Self::Service => "service",
            Self::StaleEvidence => "staleEvidence",
            Self::StaleGeneration => "staleGeneration",
            Self::StaleState => "staleState",
            Self::ValidationRefusal => "validationRefusal",
        }
    }
}

impl fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Attaches the caller-relevant classification without parsing diagnostic prose.
#[ohno::error]
#[display("{kind}: {message}")]
pub struct Failure {
    /// Machine-readable category used by the CLI and its calling skill.
    kind: ErrorKind,
    /// Human explanation that can evolve independently of the recovery category.
    message: String,
}

impl Failure {
    /// Returns the stable recovery category carried by this failure.
    #[must_use]
    pub const fn kind(&self) -> ErrorKind {
        self.kind
    }
}

/// Returns the CLI recovery classification carried by an operation failure.
///
/// The binary prefixes diagnostics with this category so calling skills can
/// distinguish authentication, invalid state, and uncertain writes without
/// parsing prose. Unclassified errors use the general `service` category.
#[must_use]
pub fn classification(error: &AppError) -> ErrorKind {
    error
        .find_source::<Failure>()
        .map_or(ErrorKind::Service, Failure::kind)
}

/// Creates a classified failure for an invalid input or external condition.
pub fn fail(kind: ErrorKind, message: impl Into<String>) -> AppError {
    Failure::new(kind, message.into()).into()
}

/// Adds classified context to a lower-level failure.
pub fn caused_by(
    kind: ErrorKind,
    message: impl Into<String>,
    error: impl Into<Box<dyn std::error::Error + Send + Sync>>,
) -> Failure {
    Failure::caused_by(kind, message.into(), error)
}

#[cfg(test)]
mod tests {
    use std::panic::{RefUnwindSafe, UnwindSafe};

    use serde::Deserialize;
    use serde::de::value::{Error, MapDeserializer, UnitDeserializer};
    use static_assertions::assert_impl_all;

    use super::ErrorKind;

    assert_impl_all!(ErrorKind: RefUnwindSafe, UnwindSafe);

    #[test]
    fn display_uses_the_serialized_category_spelling() {
        let cases = [
            (ErrorKind::AmbiguousInput, "ambiguousInput"),
            (ErrorKind::AmbiguousWrite, "ambiguousWrite"),
            (ErrorKind::Authentication, "authentication"),
            (ErrorKind::BatchTooLarge, "batchTooLarge"),
            (ErrorKind::BudgetExceeded, "budgetExceeded"),
            (ErrorKind::Contention, "contention"),
            (ErrorKind::Draft, "draft"),
            (ErrorKind::EvidenceDelivery, "evidenceDelivery"),
            (ErrorKind::ExplicitRateLimited, "explicitRateLimited"),
            (ErrorKind::IncompleteState, "incompleteState"),
            (ErrorKind::InvalidInput, "invalidInput"),
            (ErrorKind::InvalidResponse, "invalidResponse"),
            (ErrorKind::InvalidState, "invalidState"),
            (ErrorKind::Io, "io"),
            (ErrorKind::JournalFailure, "journalFailure"),
            (ErrorKind::PermissionDenied, "permissionDenied"),
            (ErrorKind::PublicationTimeout, "publicationTimeout"),
            (ErrorKind::RateLimited, "rateLimited"),
            (ErrorKind::Renderer, "renderer"),
            (ErrorKind::RetryExhausted, "retryExhausted"),
            (ErrorKind::ScopeChanged, "scopeChanged"),
            (ErrorKind::Service, "service"),
            (ErrorKind::StaleEvidence, "staleEvidence"),
            (ErrorKind::StaleGeneration, "staleGeneration"),
            (ErrorKind::StaleState, "staleState"),
            (ErrorKind::ValidationRefusal, "validationRefusal"),
        ];

        for (kind, expected) in cases {
            assert_eq!(kind.as_str(), expected);
            assert_eq!(kind.to_string(), expected);
        }
    }

    #[test]
    fn deserialize_rejects_object_valued_categories() {
        let object = MapDeserializer::<_, Error>::new(
            [("ambiguousWrite", UnitDeserializer::<Error>::new())].into_iter(),
        );
        _ = ErrorKind::deserialize(object).unwrap_err();
    }
}
