//! Compile-time guarantees of the handler traits, as doctests.
//!
//! Each failing case has a twin that compiles, so the failing one fails for
//! the reason it states and not for an unrelated mistake. The module exists
//! only while doctests are collected.

/// A handler with the right signature registers.
///
/// ```
/// use std::sync::Arc;
/// use canaveral_api::server::{register_get_installation, Context, GetInstallation, Registrar};
/// use canaveral_api::{GetInstallationParams, GetInstallationResponse, Problem};
///
/// struct Handler;
/// impl GetInstallation for Handler {
///     async fn get_installation(
///         &self,
///         _cx: &Context,
///         _params: GetInstallationParams,
///     ) -> Result<GetInstallationResponse, Problem> {
///         todo!()
///     }
/// }
/// fn register(registrar: &mut impl Registrar) {
///     register_get_installation(registrar, Arc::new(Handler));
/// }
/// ```
pub struct RightSignature;

/// A handler with a wrong return type does not implement the trait.
///
/// ```compile_fail
/// use canaveral_api::server::{Context, GetInstallation};
/// use canaveral_api::GetInstallationParams;
///
/// struct Handler;
/// impl GetInstallation for Handler {
///     async fn get_installation(
///         &self,
///         _cx: &Context,
///         _params: GetInstallationParams,
///     ) -> Result<(), ()> {
///         Ok(())
///     }
/// }
/// ```
pub struct WrongSignature;

/// `register_foundation`, the group with the fewest operations (one:
/// `getOpenApi`), accepts a type that implements all of them.
///
/// ```
/// use std::sync::Arc;
/// use canaveral_api::server::{register_foundation, Context, GetOpenApi, Registrar};
/// use canaveral_api::{GetOpenApiParams, GetOpenApiResponse, Problem};
///
/// struct Handler;
/// impl GetOpenApi for Handler {
///     async fn get_open_api(
///         &self,
///         _cx: &Context,
///         _params: GetOpenApiParams,
///     ) -> Result<GetOpenApiResponse, Problem> {
///         todo!()
///     }
/// }
/// fn register(registrar: &mut impl Registrar) {
///     register_foundation(registrar, Arc::new(Handler));
/// }
/// ```
pub struct CompleteGroup;

/// `register_foundation` refuses a type that lacks the group's one handler,
/// `GetOpenApi`.
///
/// ```compile_fail
/// use std::sync::Arc;
/// use canaveral_api::server::{register_foundation, Registrar};
///
/// struct Handler;
/// fn register(registrar: &mut impl Registrar) {
///     register_foundation(registrar, Arc::new(Handler));
/// }
/// ```
pub struct MissingHandler;
