//! Internal capture and authorship rejections retain their recovery category.

/// A capture production or classification invariant was rejected.
#[ohno::error]
pub(crate) struct ContextError;

// Keep the runtime classification in the chain without exposing error kinds.
macro_rules! classified_error {
    ($name:ident, $kind:expr, $message:literal) => {
        #[ohno::error]
        pub(crate) struct $name;

        impl $name {
            pub(crate) fn classified() -> ContextError {
                Self::caused_by(ss_ai_runtime::fail($kind, $message).into_std_error()).into()
            }
        }

        impl From<$name> for ContextError {
            fn from(error: $name) -> Self {
                Self::caused_by(error)
            }
        }
    };
    ($name:ident, $kind:expr) => {
        #[ohno::error]
        pub(crate) struct $name;

        impl $name {
            pub(crate) fn classified(message: impl Into<String>) -> ContextError {
                Self::caused_by(ss_ai_runtime::fail($kind, message).into_std_error()).into()
            }
        }

        impl From<$name> for ContextError {
            fn from(error: $name) -> Self {
                Self::caused_by(error)
            }
        }
    };
}

classified_error!(MissingCapture, ss_ai_runtime::ErrorKind::InvalidInput);
classified_error!(
    UnsupportedCaptureVersion,
    ss_ai_runtime::ErrorKind::InvalidInput
);
classified_error!(
    StaleClassificationSnapshot,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "The classification snapshot changed"
);
classified_error!(
    InvalidClassificationBatch,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Classifications must be a JSON array"
);
classified_error!(
    DuplicateClassification,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Duplicate classification"
);
classified_error!(
    TooManyClassifications,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Too many classifications"
);
classified_error!(
    ConflictingClassification,
    ss_ai_runtime::ErrorKind::InvalidInput
);
classified_error!(
    MissingCaptureThreads,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Missing capture threads"
);
classified_error!(
    MissingCaptureComments,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Missing capture comments"
);
classified_error!(
    InvalidCaptureComment,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Capture comment is not an object"
);
classified_error!(
    InvalidClassificationShape,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Classification requires only threadId, commentId and kind"
);
classified_error!(
    MissingClassificationField,
    ss_ai_runtime::ErrorKind::InvalidInput
);
classified_error!(
    InvalidClassificationKind,
    ss_ai_runtime::ErrorKind::InvalidInput
);
classified_error!(UnknownThread, ss_ai_runtime::ErrorKind::InvalidInput);
classified_error!(UnknownComment, ss_ai_runtime::ErrorKind::InvalidInput);
classified_error!(
    TooManyComments,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Too many comments"
);
classified_error!(
    AliasedCaptureOutput,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Give the capture a distinct --output-prefix"
);
classified_error!(
    MissingComparisonCapture,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Comparison capture is missing"
);
classified_error!(
    MissingComparisonSidecarTarget,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Comparison authorship sidecar points to a missing file"
);
classified_error!(
    ComparisonTargetMismatch,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Cannot compare captures of different pull requests"
);
classified_error!(
    ExistingCaptureOutput,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Capture output already exists; choose a new prefix"
);
classified_error!(
    ProviderTargetMismatch,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Provider returned a different pull request"
);
classified_error!(
    InvalidAuthorshipRecord,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Invalid authorship record"
);
classified_error!(
    MissingPathParent,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "File path requires a parent"
);
classified_error!(
    MissingPathName,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "File path requires a name"
);
classified_error!(
    MissingComparisonLock,
    ss_ai_runtime::ErrorKind::Io,
    "Comparison sidecar lock disappeared"
);
classified_error!(
    InvalidOutputLockName,
    ss_ai_runtime::ErrorKind::Io,
    "Cannot compare output lock name"
);
classified_error!(StagingNamesExhausted, ss_ai_runtime::ErrorKind::Io);
classified_error!(InvalidProviderArray, ss_ai_runtime::ErrorKind::InvalidInput);
classified_error!(
    MissingProviderIdentity,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Provider context requires an authenticated identity"
);
classified_error!(
    MissingProviderUrl,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Provider target has no URL"
);
classified_error!(
    MissingProviderPlatform,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Provider target has no platform"
);
classified_error!(
    MissingProviderTargetField,
    ss_ai_runtime::ErrorKind::InvalidInput
);
classified_error!(
    UnsupportedProviderPlatform,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Unsupported provider platform"
);
classified_error!(
    MissingPullRequest,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Missing pull request"
);
classified_error!(
    InvalidProviderComments,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Provider thread requires a comments array"
);
classified_error!(
    InvalidProviderComment,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Invalid comment"
);
classified_error!(
    InvalidProviderThread,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Invalid thread"
);
