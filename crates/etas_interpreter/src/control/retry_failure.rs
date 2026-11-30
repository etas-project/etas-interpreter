use etas_host::{HostError, HostErrorCode};

#[derive(Clone, Debug)]
pub enum RetryCause {
    Boundary(String),
    Model(ModelFailure),
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct ModelFailure {
    pub category: ModelFailureKind,
    pub http_status: Option<u16>,
    pub retryable: bool,
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelFailureKind {
    Http,
    Unavailable,
    Timeout,
    InvalidResponse,
    Truncated,
    Refused,
    InvalidOutput,
    InvalidToolCall,
}

impl ModelFailureKind {
    pub fn category(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Unavailable => "unavailable",
            Self::Timeout => "timeout",
            Self::InvalidResponse => "invalid_response",
            Self::Truncated => "truncated",
            Self::Refused => "refused",
            Self::InvalidOutput => "invalid_output",
            Self::InvalidToolCall => "invalid_tool_call",
        }
    }
}

impl ModelFailure {
    pub fn from_host(error: &HostError, provider_response: bool) -> Option<Self> {
        let http_status = error
            .details
            .iter()
            .find(|detail| detail.key == "status")
            .and_then(|detail| detail.value.parse::<u16>().ok())
            .filter(|status| (100..=599).contains(status));
        let category = match error.code {
            HostErrorCode::ProviderRejected if http_status.is_some() => ModelFailureKind::Http,
            HostErrorCode::ProviderRejected => ModelFailureKind::Refused,
            HostErrorCode::ProviderUnavailable => ModelFailureKind::Unavailable,
            HostErrorCode::TimedOut => ModelFailureKind::Timeout,
            HostErrorCode::IncompleteResponse => ModelFailureKind::Truncated,
            // InvalidResponse also describes host bookkeeping errors (including mismatched IDs).
            HostErrorCode::InvalidResponse if provider_response || http_status.is_some() => {
                ModelFailureKind::InvalidResponse
            }
            _ => return None,
        };
        Some(Self {
            category,
            http_status,
            retryable: !provider_response,
        })
    }

    pub fn summary(self) -> &'static str {
        match (self.category, self.http_status) {
            (ModelFailureKind::Http, Some(401)) => "The model provider rejected authentication.",
            (ModelFailureKind::Http, Some(402)) => "The model provider requires payment.",
            (ModelFailureKind::Http, Some(429)) => "The model provider rate-limited the request.",
            (ModelFailureKind::Http, _) => "The model provider returned an HTTP error.",
            (ModelFailureKind::Unavailable, _) => "The model provider could not be reached.",
            (ModelFailureKind::Timeout, _) => "The model request timed out.",
            (ModelFailureKind::InvalidResponse, _) => {
                "The model provider returned an invalid response."
            }
            (ModelFailureKind::Truncated, _) => "The model stopped before completing its response.",
            (ModelFailureKind::Refused, _) => "The model provider declined to generate a response.",
            (ModelFailureKind::InvalidOutput, _) => {
                "The model output did not match the requested schema."
            }
            (ModelFailureKind::InvalidToolCall, _) => "The model returned an invalid tool call.",
        }
    }
}

impl RetryCause {
    pub fn message(&self) -> &str {
        match self {
            Self::Boundary(message) => message,
            Self::Model(failure) => failure.summary(),
        }
    }
}
