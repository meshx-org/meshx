//! app-registry — workspace app manifest API over `meshx:query`.
//!
//! A wasm component that claims the app-manifest tables (app, app_handler,
//! app_intent_filter, app_handler_endpoint, app_keybinding, app_navigation,
//! app_component_import, app_asset) and serves them as a REST API via axum. The shape follows
//! Android's manifest — see `claim.rs`. Data is written by the
//! deployer that renders an app (`meshx dev` locally) through the internal
//! `/v1/install/…` routes (`install.rs`), and queried through the
//! `meshx:query/store` import.
//!
//! An axum router with a utoipa OpenAPI doc behind a `wasip3` HTTP handler;
//! no tokio.

// The meshx:query package is the one meshx-query-store binds, so the two
// never drift.
wit_bindgen::generate!({
    path: [
        "../../crates/meshx-query-store/wit/deps/meshx-query-0.2.0",
        "wit",
    ],
    world: "meshx:app-registry/app-registry",
    generate_all,
});

pub use meshx::query::{schema, store};

mod claim;
mod dto;
mod error;
mod install;
mod query;
mod routes;

use axum::extract::DefaultBodyLimit;
use axum::Router;
use utoipa::openapi::OpenApi;
use utoipa::OpenApi as _;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use wasip3::http::types::{self, ErrorCode};
use wasip3::http_compat::{http_from_wasi_request, http_into_wasi_response};

const HOLDER: &str = "urn:meshx:workspace:app-registry";
const SOURCE: &str = "content";

// ---------------------------------------------------------------------------
// Requirements export (static claim)
// ---------------------------------------------------------------------------

struct Requirements;

export!(Requirements);

impl exports::meshx::query::requirements::Guest for Requirements {
    async fn claim(_source: String) -> schema::Claim {
        schema::Claim {
            holder: HOLDER.to_string(),
            version: Some(claim::VERSION),
            tables: claim::tables(),
        }
    }

    async fn migrate(_source: String, _from: u32, _to: u32) -> Result<(), String> {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// HTTP handler export (axum router served via wasip3)
// ---------------------------------------------------------------------------

#[derive(utoipa::OpenApi)]
#[openapi(
    info(title = "App Registry", version = "0.1.0"),
    tags((name = "Apps"), (name = "Assets"), (name = "Install")),
    paths(routes::get_asset),
    components(schemas(
        dto::AppDto,
        dto::AppDetailDto,
        dto::AppHandlerDto,
        dto::IntentFilterDto,
        dto::EndpointGrantDto,
        dto::AssetDto,
        install::HandlerEntry,
        install::AppEntry,
        install::IconEntry,
        install::HandlerSpec,
        install::RendererEntry,
        install::ImportEntry,
        install::EndpointEntry,
        install::FiltersBody,
        install::FilterEntry,
        install::AssetsBody,
        install::AssetEntry,
        dto::NavigationItemDto,
        dto::KeybindingDto,
        dto::IconDto,
        dto::RendererDto,
        dto::IntentDto,
        dto::ListResponse<dto::AppDto>,
        dto::ListResponse<dto::NavigationItemDto>,
        dto::ListResponse<dto::AppHandlerDto>,
        dto::ListResponse<dto::KeybindingDto>,
        dto::DataResponse<dto::AppDetailDto>,
        error::ErrorBody,
    )),
)]
struct ApiDoc;

pub fn build() -> (Router, OpenApi) {
    let (router, api) = OpenApiRouter::with_openapi(ApiDoc::openapi())
        .routes(routes!(routes::list_apps))
        .routes(routes!(routes::get_app))
        .routes(routes!(routes::get_navigation))
        .routes(routes!(routes::get_handlers))
        .routes(routes!(routes::get_keybindings))
        .routes(routes!(routes::api_json))
        .routes(routes!(routes::put_handler, routes::delete_handler))
        .routes(routes!(routes::put_filters, routes::delete_filters))
        .routes(routes!(routes::put_assets, routes::delete_assets))
        .split_for_parts();
    // `{*path}` is axum's catch-all, which the OpenAPI path cannot spell; the
    // route is documented through `ApiDoc` as `{path}` instead.
    let router = router
        .route(
            "/v1/apps/{id}/assets/{*path}",
            axum::routing::get(routes::get_asset),
        )
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES));
    (router, api)
}

/// The largest request body. A package's files (at most 16 MiB from
/// the deployer) travel base64 in one `PUT …/assets`, a third larger,
/// and a small JSON file travels parsed as well; axum's default is 2 MiB.
const MAX_BODY_BYTES: usize = 48 * 1024 * 1024;

struct App;

wasip3::http::service::export!(App);

impl wasip3::exports::http::handler::Guest for App {
    async fn handle(request: types::Request) -> Result<types::Response, ErrorCode> {
        let request = http_from_wasi_request(request)?;
        let (router, _) = build();
        let response = tower::ServiceExt::oneshot(router, request)
            .await
            .unwrap_or_else(|err| match err {});
        http_into_wasi_response(response)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_claim_has_eight_tables() {
        let c = schema::Claim {
            holder: HOLDER.to_string(),
            version: Some(claim::VERSION),
            tables: claim::tables(),
        };
        assert_eq!(c.holder, "urn:meshx:workspace:app-registry");
        assert_eq!(c.version, Some(3));
        assert_eq!(c.tables.len(), 8);
        let names: Vec<&str> = c.tables.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "app",
                "app_handler",
                "app_intent_filter",
                "app_handler_endpoint",
                "app_keybinding",
                "app_navigation",
                "app_component_import",
                "app_asset"
            ]
        );
    }

    #[test]
    fn endpoint_auth_defaults_to_none_and_assets_hold_bytes() {
        let endpoint = claim::app_handler_endpoint();
        let auth = endpoint.columns.iter().find(|c| c.name == "auth").unwrap();
        assert!(auth.required);
        assert!(matches!(&auth.default, Some(schema::Value::Text(v)) if v == "none"));
        assert!(endpoint.columns.iter().any(|c| c.name == "origin"));
        let asset = claim::app_asset();
        let blob = asset.columns.iter().find(|c| c.name == "blob").unwrap();
        assert!(matches!(blob.kind, schema::Kind::Bytes));
        assert!(blob.default.is_none());
        let app_id = asset.columns.iter().find(|c| c.name == "app_id").unwrap();
        assert_eq!(app_id.references.as_deref(), Some("app"));
        let import = claim::app_component_import();
        let handler_id = import
            .columns
            .iter()
            .find(|c| c.name == "handler_id")
            .unwrap();
        assert_eq!(handler_id.references.as_deref(), Some("app_handler"));
    }

    #[test]
    fn app_table_sort_order_has_default() {
        let t = claim::app();
        let col = t.columns.iter().find(|c| c.name == "sort_order").unwrap();
        assert!(col.required);
        assert!(col.index);
        assert!(matches!(col.default, Some(schema::Value::Integer(0))));
    }

    #[test]
    fn navigation_references_self_and_app() {
        let t = claim::app_navigation();
        let app_id = t.columns.iter().find(|c| c.name == "app_id").unwrap();
        let parent_id = t.columns.iter().find(|c| c.name == "parent_id").unwrap();
        assert_eq!(app_id.references.as_deref(), Some("app"));
        assert_eq!(parent_id.references.as_deref(), Some("app_navigation"));
    }

    #[test]
    fn handlers_have_a_kind() {
        let handler = claim::app_handler();
        let kind = handler.columns.iter().find(|c| c.name == "kind").unwrap();
        assert!(kind.required);
        assert!(matches!(&kind.default, Some(schema::Value::Text(v)) if v == "activity"));
    }

    #[test]
    fn openapi_doc_is_valid() {
        let (_, api) = build();
        let json = api.to_json().expect("serialize");
        assert!(json.contains("/v1/apps"));
        assert!(json.contains("AppDto"));
        assert!(json.contains("/v1/apps/{id}/handlers"));
        assert!(json.contains("/v1/apps/{id}/assets/{path}"));
        assert!(json.contains("/v1/install/apps/{app}/handlers/{workload}"));
        assert!(json.contains("/v1/install/apps/{app}/handlers/{workload}/filters/{export}"));
        assert!(json.contains("/v1/install/apps/{app}/assets"));
        assert!(json.contains("deleteAppHandler"));
        assert!(json.contains("putAppHandler"));
    }
}
