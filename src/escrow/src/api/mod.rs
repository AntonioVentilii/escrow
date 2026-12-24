/// Defines the result of an endpoint: `Ok` with `$ok`, or `Err` with an
/// `EscrowError`. Each endpoint has its own name because a plain `Result`
/// becomes `Result_1`, `Result_2`, ... in the Candid interface, and those
/// names move whenever an endpoint is added. `Ok` is boxed because the views
/// are far larger than the error.
macro_rules! candid_result {
    ($name:ident, $ok:ty) => {
        #[derive(::candid::CandidType, ::candid::Deserialize, Clone, Debug)]
        pub enum $name {
            Ok(Box<$ok>),
            Err($crate::api::deals::errors::EscrowError),
        }

        impl From<Result<$ok, $crate::api::deals::errors::EscrowError>> for $name {
            fn from(result: Result<$ok, $crate::api::deals::errors::EscrowError>) -> Self {
                match result {
                    Ok(v) => Self::Ok(Box::new(v)),
                    Err(e) => Self::Err(e),
                }
            }
        }
    };
}

pub mod admin;
pub mod arbitrators;
pub mod deals;
pub mod disputes;
pub mod icrc7;
pub mod reliability;
