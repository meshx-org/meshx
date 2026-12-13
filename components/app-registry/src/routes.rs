//! HTTP handlers — extract, call query, map to DTO.

use axum::extract::{FromRequestParts, Path};
use axum::http::request::Parts;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;

use crate::dto::*;
use crate::error::{ApiError, ErrorBody};
use crate::install;
use crate::query;

/// List all apps.
#[utoipa::path(
    get, path = "/v1/apps", tag = "Apps",
    operation_id = "listApps",
    responses(
        (status = 200, body = ListResponse<AppDto>),
        (status = 503, body = ErrorBody),
    ),
)]
pub async fn list_apps() -> Result<Json<ListResponse<AppDto>>, ApiError> {
    let client = query::open().await?;
    let result = client.query(query::all_sorted("app")).await?;
    let data: Vec<AppDto> = query::rows(&result).iter().map(query::to_app).collect();
    let total = data.len();
    Ok(Json(ListResponse { data, total }))
}

/// Get an app with all related data.
#[utoipa::path(
    get, path = "/v1/apps/{id}", tag = "Apps",
    operation_id = "getApp",
    params(("id" = String, Path)),
    responses(
        (status = 200, body = DataResponse<AppDetailDto>),
        (status = 404, body = ErrorBody),
        (status = 503, body = ErrorBody),
    ),
)]
pub async fn get_app(Path(id): Path<String>) -> Result<Json<DataResponse<AppDetailDto>>, ApiError> {
    let client = query::open().await?;

    let app_result = client.query(query::by_id("app", &id)).await?;
    let app_rows = query::rows(&app_result);
    let Some(app_row) = app_rows.first() else {
        return Err(ApiError::not_found("app not found"));
    };

    let navigation = client
        .query(query::by_fk("app_navigation", "app_id", &id))
        .await
        .map(|r| query::rows(&r).iter().map(query::to_navigation).collect())
        .unwrap_or_default();

    let handlers = query::handlers_with_filters(&client, &id).await?;

    let keybindings = client
        .query(query::by_fk_unsorted("app_keybinding", "app_id", &id))
        .await
        .map(|r| query::rows(&r).iter().map(query::to_keybinding).collect())
        .unwrap_or_default();

    let imports = query::union_of_imports(&handlers);
    let assets = query::assets_for_app(&client, &id).await?;

    Ok(Json(DataResponse {
        data: AppDetailDto {
            app: query::to_app(app_row),
            navigation,
            handlers,
            keybindings,
            imports,
            assets,
        },
    }))
}

/// Get an app's navigation tree.
#[utoipa::path(
    get, path = "/v1/apps/{id}/navigation", tag = "Apps",
    operation_id = "getAppNavigation",
    params(("id" = String, Path)),
    responses(
        (status = 200, body = ListResponse<NavigationItemDto>),
        (status = 503, body = ErrorBody),
    ),
)]
pub async fn get_navigation(
    Path(id): Path<String>,
) -> Result<Json<ListResponse<NavigationItemDto>>, ApiError> {
    let client = query::open().await?;
    let result = client
        .query(query::by_fk("app_navigation", "app_id", &id))
        .await?;
    let data: Vec<NavigationItemDto> = query::rows(&result)
        .iter()
        .map(query::to_navigation)
        .collect();
    let total = data.len();
    Ok(Json(ListResponse { data, total }))
}

/// Get an app's handlers with intent filters, endpoint grants and imports.
#[utoipa::path(
    get, path = "/v1/apps/{id}/handlers", tag = "Apps",
    operation_id = "getAppHandlers",
    params(("id" = String, Path)),
    responses(
        (status = 200, body = ListResponse<AppHandlerDto>),
        (status = 503, body = ErrorBody),
    ),
)]
pub async fn get_handlers(
    Path(id): Path<String>,
) -> Result<Json<ListResponse<AppHandlerDto>>, ApiError> {
    let client = query::open().await?;
    let data = query::handlers_with_filters(&client, &id).await?;
    let total = data.len();
    Ok(Json(ListResponse { data, total }))
}

/// Get an app's keybindings.
#[utoipa::path(
    get, path = "/v1/apps/{id}/keybindings", tag = "Apps",
    operation_id = "getAppKeybindings",
    params(("id" = String, Path)),
    responses(
        (status = 200, body = ListResponse<KeybindingDto>),
        (status = 503, body = ErrorBody),
    ),
)]
pub async fn get_keybindings(
    Path(id): Path<String>,
) -> Result<Json<ListResponse<KeybindingDto>>, ApiError> {
    let client = query::open().await?;
    let result = client
        .query(query::by_fk_unsorted("app_keybinding", "app_id", &id))
        .await?;
    let data: Vec<KeybindingDto> = query::rows(&result)
        .iter()
        .map(query::to_keybinding)
        .collect();
    let total = data.len();
    Ok(Json(ListResponse { data, total }))
}

/// Serve one file of the app's package with its content type. `path` is
/// relative to the package root (`assets/icons/app.svg`). Registered on the
/// axum router as `/v1/apps/{id}/assets/{*path}`.
#[utoipa::path(
    get, path = "/v1/apps/{id}/assets/{path}", tag = "Assets",
    operation_id = "getAppAsset",
    params(("id" = String, Path), ("path" = String, Path, description = "May contain `/`")),
    responses(
        (status = 200, description = "The file, with its content type and `ETag` (the sha256)"),
        (status = 404, body = ErrorBody),
        (status = 503, body = ErrorBody),
    ),
)]
pub async fn get_asset(Path((id, path)): Path<(String, String)>) -> Result<Response, ApiError> {
    let client = query::open().await?;
    let Some(file) = query::asset_file(&client, &id, &path).await? else {
        return Err(ApiError::not_found("asset not found"));
    };
    let content_type = file
        .content_type
        .as_deref()
        .and_then(|ct| HeaderValue::from_str(ct).ok())
        .unwrap_or(HeaderValue::from_static("application/octet-stream"));
    let mut response = (StatusCode::OK, file.bytes).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, content_type);
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    // A package's HTML or SVG opened directly must not run as this origin,
    // which also takes the install writes. As an image it is unaffected.
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("sandbox"),
    );
    if let Some(etag) = file
        .hash
        .and_then(|h| HeaderValue::from_str(&format!("\"{h}\"")).ok())
    {
        headers.insert(header::ETAG, etag);
    }
    Ok(response)
}

// ---------------------------------------------------------------------------
// Install writes — for the deployer only.
// ---------------------------------------------------------------------------

/// The environment variable that holds the deployer's token. When the host
/// sets it, as `meshx dev` does, every install request must carry it as
/// `Authorization: Bearer <token>`. Without it the deployment must keep the
/// install routes off any public route.
pub const INSTALL_TOKEN_ENV: &str = "MESHX_REGISTRY_INSTALL_TOKEN";

/// An install request the deployer sent.
pub struct Deployer;

impl<S: Send + Sync> FromRequestParts<S> for Deployer {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, ApiError> {
        let expected = std::env::var(INSTALL_TOKEN_ENV).ok();
        let given = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok());
        if authorized(expected.as_deref(), given) {
            Ok(Deployer)
        } else {
            Err(ApiError::Unauthorized)
        }
    }
}

/// Whether `authorization` carries the `expected` token; anything does when
/// no token is set.
pub(crate) fn authorized(expected: Option<&str>, authorization: Option<&str>) -> bool {
    let Some(expected) = expected.filter(|t| !t.is_empty()) else {
        return true;
    };
    let Some(given) = authorization.and_then(|v| v.strip_prefix("Bearer ")) else {
        return false;
    };
    // Compared in time that does not depend on where they differ.
    given.len() == expected.len()
        && given
            .bytes()
            .zip(expected.bytes())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0
}

/// Install one handler: upsert the app row and the handler `<app>.<workload>`,
/// replace its imports and endpoint grants.
#[utoipa::path(
    put, path = "/v1/install/apps/{app}/handlers/{workload}", tag = "Install",
    operation_id = "putAppHandler",
    params(("app" = String, Path), ("workload" = String, Path)),
    request_body = install::HandlerEntry,
    responses(
        (status = 204),
        (status = 401, body = ErrorBody),
        (status = 400, body = ErrorBody),
        (status = 409, body = ErrorBody),
        (status = 503, body = ErrorBody),
    ),
)]
pub async fn put_handler(
    _: Deployer,
    Path((app, workload)): Path<(String, String)>,
    Json(entry): Json<install::HandlerEntry>,
) -> Result<StatusCode, ApiError> {
    let client = query::open().await?;
    install::put_handler(&client, &app, &workload, &entry).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Remove one handler with its filters, imports and endpoint grants; the app
/// row too when nothing else is left of it.
#[utoipa::path(
    delete, path = "/v1/install/apps/{app}/handlers/{workload}", tag = "Install",
    operation_id = "deleteAppHandler",
    params(("app" = String, Path), ("workload" = String, Path)),
    responses(
        (status = 204),
        (status = 401, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 503, body = ErrorBody),
    ),
)]
pub async fn delete_handler(
    _: Deployer,
    Path((app, workload)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let client = query::open().await?;
    install::delete_handler(&client, &app, &workload).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Replace the intent filters one export of the handler answers.
#[utoipa::path(
    put, path = "/v1/install/apps/{app}/handlers/{workload}/filters/{export}", tag = "Install",
    operation_id = "putAppHandlerFilters",
    params(("app" = String, Path), ("workload" = String, Path), ("export" = String, Path)),
    request_body = install::FiltersBody,
    responses(
        (status = 204),
        (status = 401, body = ErrorBody),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 503, body = ErrorBody),
    ),
)]
pub async fn put_filters(
    _: Deployer,
    Path((app, workload, export)): Path<(String, String, String)>,
    Json(body): Json<install::FiltersBody>,
) -> Result<StatusCode, ApiError> {
    let client = query::open().await?;
    install::put_filters(&client, &app, &workload, &export, &body).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Remove the intent filters one export of the handler answers.
#[utoipa::path(
    delete, path = "/v1/install/apps/{app}/handlers/{workload}/filters/{export}", tag = "Install",
    operation_id = "deleteAppHandlerFilters",
    params(("app" = String, Path), ("workload" = String, Path), ("export" = String, Path)),
    responses(
        (status = 204),
        (status = 401, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 503, body = ErrorBody),
    ),
)]
pub async fn delete_filters(
    _: Deployer,
    Path((app, workload, export)): Path<(String, String, String)>,
) -> Result<StatusCode, ApiError> {
    let client = query::open().await?;
    install::delete_filters(&client, &app, &workload, &export).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Replace the app's package files (`app_asset`). Creates a bare app row
/// when the app has none yet.
#[utoipa::path(
    put, path = "/v1/install/apps/{app}/assets", tag = "Install",
    operation_id = "putAppAssets",
    params(("app" = String, Path)),
    request_body = install::AssetsBody,
    responses(
        (status = 204),
        (status = 401, body = ErrorBody),
        (status = 400, body = ErrorBody),
        (status = 503, body = ErrorBody),
    ),
)]
pub async fn put_assets(
    _: Deployer,
    Path(app): Path<String>,
    Json(body): Json<install::AssetsBody>,
) -> Result<StatusCode, ApiError> {
    let client = query::open().await?;
    install::put_assets(&client, &app, &body).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Remove the app's package files; the app row too when nothing else is
/// left of it.
#[utoipa::path(
    delete, path = "/v1/install/apps/{app}/assets", tag = "Install",
    operation_id = "deleteAppAssets",
    params(("app" = String, Path)),
    responses(
        (status = 204),
        (status = 401, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 503, body = ErrorBody),
    ),
)]
pub async fn delete_assets(_: Deployer, Path(app): Path<String>) -> Result<StatusCode, ApiError> {
    let client = query::open().await?;
    install::delete_assets(&client, &app).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// OpenAPI JSON document.
#[utoipa::path(
    get, path = "/api-json", tag = "Apps",
    operation_id = "getApiJson",
    responses((status = 200, content_type = "application/json")),
)]
pub async fn api_json() -> Json<serde_json::Value> {
    let (_, api) = crate::build();
    Json(serde_json::to_value(api).unwrap_or_default())
}
