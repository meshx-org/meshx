//! Response DTOs — `snake_case`, `Serialize`, `ToSchema`.

use serde::Serialize;
use serde_json::Value as Json;
use utoipa::ToSchema;

#[derive(Debug, Serialize, ToSchema)]
pub struct IconDto {
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub value: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RendererDto {
    #[serde(rename = "type")]
    pub kind: Option<String>,
    #[serde(rename = "ref")]
    pub reference: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct IntentDto {
    pub action: Option<String>,
    pub uri: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AppDto {
    pub id: String,
    pub name: Option<String>,
    pub icon: IconDto,
    pub accent: Option<String>,
    pub version: Option<String>,
    pub renderer: RendererDto,
    pub sort_order: i64,
    pub primary_action: Option<Json>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AppDetailDto {
    #[serde(flatten)]
    pub app: AppDto,
    pub navigation: Vec<NavigationItemDto>,
    pub handlers: Vec<AppHandlerDto>,
    pub keybindings: Vec<KeybindingDto>,
    /// Every WIT interface the app's handlers import, with its version:
    /// the union over `handlers[].imports`, sorted.
    pub imports: Vec<String>,
    /// The app's package files (`app_asset`), without their bytes; fetch one
    /// at `/v1/apps/{id}/assets/{path}`.
    pub assets: Vec<AssetDto>,
}

/// One file of an app's package. `path` is relative to the package root
/// (`assets/icons/app.svg`); `hash` is the sha256 of the bytes, hex.
#[derive(Debug, Serialize, ToSchema)]
pub struct AssetDto {
    pub path: String,
    pub content_type: Option<String>,
    pub size: Option<i64>,
    pub hash: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct NavigationItemDto {
    pub id: String,
    pub parent_id: Option<String>,
    pub kind: Option<String>,
    pub label: Option<String>,
    pub icon: IconDto,
    pub style: Option<String>,
    pub badge: Option<i64>,
    pub intent: IntentDto,
    pub sort_order: i64,
    pub block: Option<Json>,
    pub checkable: Option<bool>,
    pub checked: Option<bool>,
    pub is_open: Option<bool>,
    pub section_actions: Option<Json>,
}

/// One unit an intent resolves to — Android's activity, service or receiver.
#[derive(Debug, Serialize, ToSchema)]
pub struct AppHandlerDto {
    pub id: String,
    pub app_id: Option<String>,
    /// `activity` | `service` | `receiver`.
    pub kind: String,
    pub layout: Option<String>,
    pub renderer: RendererDto,
    /// The WIT interfaces this handler's component imports, with versions
    /// (`meshx:query/store@0.2.0`), sorted.
    pub imports: Vec<String>,
    pub intent_filters: Vec<IntentFilterDto>,
    /// Endpoints this handler is granted the right to call. Empty for
    /// handlers that need none; the shell turns each into an HTTP capability.
    pub http_endpoints: Vec<EndpointGrantDto>,
}

/// One endpoint grant: a named endpoint the handler may call, optionally
/// narrowed to some path prefixes and methods (null = any). `endpoint` is the
/// http-client resource's name in the manifest, `origin` its resolved URL
/// (scheme, host, port; no trailing slash; null on fixture rows), `auth` how
/// the shell authenticates calls: `session` or `none`.
#[derive(Debug, Serialize, ToSchema)]
pub struct EndpointGrantDto {
    pub endpoint: Option<String>,
    pub origin: Option<String>,
    /// `session` | `none`.
    pub auth: String,
    pub paths: Option<Json>,
    pub methods: Option<Json>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct IntentFilterDto {
    pub id: String,
    pub handler_id: Option<String>,
    pub action: Option<String>,
    pub uri_pattern: Option<String>,
    pub mime_type: Option<String>,
    pub categories: Option<Json>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct KeybindingDto {
    pub id: String,
    pub app_id: Option<String>,
    pub label: Option<String>,
    pub default_binding: Option<String>,
    pub intent: IntentDto,
    pub category: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ListResponse<T: Serialize + ToSchema> {
    pub data: Vec<T>,
    pub total: usize,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DataResponse<T: Serialize + ToSchema> {
    pub data: T,
}
