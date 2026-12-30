use spark::{operator::rpc::is_temporary_code, services::ServiceError};
use thiserror::Error;

#[derive(Error, Debug, Clone)]
pub enum SparkWalletError {
    #[error("Validation error: {0}")]
    ValidationError(String),

    #[error("Insufficient funds{}", .token_identifier.as_deref().map(|t| format!(" for token {t}")).unwrap_or_default())]
    InsufficientFunds {
        /// The token that cannot cover the payment. Unset when the shortfall is
        /// in sats.
        token_identifier: Option<String>,
    },

    #[error("Invalid network")]
    InvalidNetwork,

    #[error("Invalid address: {0}")]
    InvalidAddress(String),

    #[error("Invalid output index")]
    InvalidOutputIndex,

    #[error("Self payment not allowed")]
    SelfPaymentNotAllowed,

    #[error("Leaves not found")]
    LeavesNotFound,

    #[error("Not a deposit output")]
    NotADepositOutput,

    #[error("Signer error: {0}")]
    SignerServiceError(#[from] spark::signer::SignerError),

    #[error("Deposit address used")]
    DepositAddressUsed,

    #[error("Operator RPC error: {0}")]
    OperatorRpcError(Box<spark::operator::rpc::OperatorRpcError>),

    #[error("Operator pool error: {0}")]
    OperatorPoolError(String),

    #[error("Address error: {0}")]
    AddressError(#[from] spark::address::error::AddressError),

    #[error("Tree service error: {0}")]
    TreeServiceError(#[source] spark::tree::TreeServiceError),

    #[error("Token output service error: {0}")]
    TokenOutputServiceError(#[source] spark::token::TokenOutputServiceError),

    #[error("Service error: {0}")]
    ServiceError(#[source] spark::services::ServiceError),

    #[error("SSP error: {0}")]
    SspError(#[from] spark::ssp::ServiceProviderError),

    #[error("Generic error: {0}")]
    Generic(String),
}

impl SparkWalletError {
    /// Whether the service provider refused a static deposit because its credit
    /// after fees would be below the dust limit.
    pub fn is_deposit_below_dust_limit(&self) -> bool {
        use spark::{services::ServiceError, ssp::ServiceProviderError};
        matches!(
            self,
            Self::SspError(ServiceProviderError::DepositBelowDustLimit(_))
                | Self::ServiceError(ServiceError::ServiceProviderError(
                    ServiceProviderError::DepositBelowDustLimit(_)
                ))
        )
    }
}

impl From<spark::operator::rpc::OperatorRpcError> for SparkWalletError {
    fn from(error: spark::operator::rpc::OperatorRpcError) -> Self {
        SparkWalletError::OperatorRpcError(Box::new(error))
    }
}

/// A shortfall becomes [`SparkWalletError::InsufficientFunds`], whichever
/// service reports it: without a token for sats, with its token for a token.
/// A token error that names no token stays as it is: its outputs are spent or
/// held, as after a payment that went out, so it is no proof of a shortfall.
impl From<spark::tree::TreeServiceError> for SparkWalletError {
    fn from(error: spark::tree::TreeServiceError) -> Self {
        use spark::tree::TreeServiceError;
        if matches!(
            error,
            TreeServiceError::InsufficientFunds
                | TreeServiceError::ServiceError(ServiceError::InsufficientFunds)
        ) {
            SparkWalletError::InsufficientFunds {
                token_identifier: None,
            }
        } else {
            SparkWalletError::TreeServiceError(error)
        }
    }
}

impl From<ServiceError> for SparkWalletError {
    fn from(error: ServiceError) -> Self {
        if matches!(error, ServiceError::InsufficientFunds) {
            return SparkWalletError::InsufficientFunds {
                token_identifier: None,
            };
        }
        if let ServiceError::InsufficientTokenFunds {
            token_identifier: Some(token),
        } = error
        {
            return SparkWalletError::InsufficientFunds {
                token_identifier: Some(token),
            };
        }
        SparkWalletError::ServiceError(error)
    }
}

impl From<TokenOutputServiceError> for SparkWalletError {
    fn from(error: TokenOutputServiceError) -> Self {
        if let TokenOutputServiceError::InsufficientFunds {
            token_identifier: Some(token),
        } = error
        {
            return SparkWalletError::InsufficientFunds {
                token_identifier: Some(token),
            };
        }
        SparkWalletError::TokenOutputServiceError(error)
    }
}

impl SparkWalletError {
    pub fn is_operator_unavailable(&self) -> bool {
        match self {
            SparkWalletError::OperatorRpcError(error)
            | SparkWalletError::ServiceError(ServiceError::ServiceConnectionError(error))
            | SparkWalletError::TreeServiceError(spark::tree::TreeServiceError::RpcError(error)) => {
                error.is_unavailable()
            }
            SparkWalletError::ServiceError(ServiceError::RequestError(status)) => {
                is_temporary_code(status.code())
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use spark::operator::rpc::OperatorRpcError;
    use tonic::{Code, Status};

    use super::*;

    fn operator_status(code: Code) -> SparkWalletError {
        SparkWalletError::ServiceError(ServiceError::ServiceConnectionError(Box::new(
            OperatorRpcError::Connection(Box::new(Status::new(code, "operator"))),
        )))
    }

    #[test]
    fn unreachable_or_busy_operators_are_unavailable() {
        for code in [
            Code::Unavailable,
            Code::DeadlineExceeded,
            Code::ResourceExhausted,
            Code::Aborted,
        ] {
            assert!(operator_status(code).is_operator_unavailable(), "{code:?}");
        }
        let transport = SparkWalletError::from(OperatorRpcError::Transport("refused".to_string()));
        assert!(transport.is_operator_unavailable());
    }

    #[test]
    fn a_refusal_is_not_unavailability() {
        for code in [
            Code::FailedPrecondition,
            Code::InvalidArgument,
            Code::NotFound,
            Code::PermissionDenied,
            Code::Internal,
        ] {
            assert!(!operator_status(code).is_operator_unavailable(), "{code:?}");
        }
        assert!(
            !SparkWalletError::ValidationError("invalid".to_string()).is_operator_unavailable()
        );
    }
}
