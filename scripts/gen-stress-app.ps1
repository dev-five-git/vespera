<#
.SYNOPSIS
  Emit a standalone vespera "stress app" with N routes (macro scaling test).

.DESCRIPTION
  Writes a self-contained crate (own [workspace], so it never joins
  `cargo build --workspace`) under target/stress-app/rN by default. Mix per
  route i: a Req/Resp struct pair; every 10th a 12-variant enum; every 20th a
  `schema_type!` pick derivation; every 25th a 40-field struct; every 30th a
  self-referential (circular) node; every route references a shared 8-deep
  nesting chain and the generic `Page<T>` wrapper. 50 handlers per route file.
  -Extended varies the handler shapes by i % 5 (output under target/stress-app/xN):
  `Validated<Json<Req>>`, a `Query<SharedPagination>` shared by many routes
  returning the crate-local `type AppResult<T> = Result<Json<T>, AppError>`
  alias, a struct-typed `Path<ItemPath>` returning `Result<Json<T>, AppError>`,
  and a query + body returning the alias under a `use .. as ApiResult` rename
  (the fifth keeps the default shape).
  -Rich adds, per route, a payload exercising the schema converter's slower
  paths: doc comments, serde rename / alias / default, `#[schema(...)]`
  constraints, a flattened member, generic instances (`Page<Req>`,
  `Envelope<Circle>`) as fields and an internally tagged enum with
  newtype-over-struct variants (an `x` after the output prefix: `rxN`).
  -Orm adds a sea-orm dependency and src/orm/: Routes/10 (min 6) SeaORM entity
  models in a belongs_to / has_many chain plus a has_one detail entity each, with
  `schema_type!` derivations over them (name / pick / omit / partial / omit_default
  + add / rename_all, the has_one, a picked has_many, a relation_adapters card, so
  `from_model` too), plus a `#[serde(default)]`-heavy `Settings` struct with garde
  rules and 4 more (partial / pick / omit / multipart) (output suffix `o`).
  Measure with scripts/measure-stress.ps1.
#>
param(
  [Parameter(Mandatory)] [int]$Routes,
  [string]$Out = "",
  [switch]$Control,
  [string]$Keep = "",
  [switch]$Extended,
  [switch]$Rich,
  [switch]$Orm
)
$ErrorActionPreference = "Stop"
$repo = Split-Path -Parent $PSScriptRoot
if (-not $Out) { $Out = Join-Path $repo ("target\stress-app\" + $(if ($Control) { "c" } elseif ($Extended) { "x" } else { "r" }) + $(if ($Rich) { "x" } else { "" }) + $(if ($Orm) { "o" } else { "" }) + $Routes) }
# .NET file APIs (WriteAllText) resolve a relative path against the process
# directory, which `Set-Location` does not change: resolve it once, against
# the PowerShell location, so every later use names the same directory.
$Out = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Out)
$repoFwd = $repo -replace '\\', '/'
New-Item -ItemType Directory -Force -Path "$Out\src\routes", "$Out\src\models", "$Out\src\orm" | Out-Null

$toml = @"
[package]
name = "stress-app"
version = "0.0.0"
edition = "2024"
publish = false

[workspace]

[features]
extra = []

[dependencies]
vespera = { path = "$repoFwd/crates/vespera" }
serde = { version = "1", features = ["derive"] }
"@
if ($Orm) { $toml += "`nsea-orm = { version = `"^2.0.4`", default-features = false, features = [`"macros`", `"with-chrono`"] }`n" }
[IO.File]::WriteAllText("$Out\Cargo.toml", $toml)
if (Test-Path "$repo\Cargo.lock") { Copy-Item "$repo\Cargo.lock" "$Out\Cargo.lock" -Force }

[IO.File]::WriteAllText("$Out\src\lib.rs", @"
#![allow(clippy::all, clippy::pedantic, unused, deprecated)]
pub mod models;
$(if ($Orm) { "pub mod orm;" } else { "" })
mod routes;
use vespera::{axum, vespera};
pub fn create_app() -> axum::Router {
    vespera!(openapi = "openapi.json", title = "Stress", version = "1.0.0")
}
"@)

$hub = New-Object Text.StringBuilder
[void]$hub.AppendLine("use serde::{Deserialize, Serialize};`nuse vespera::Schema;`n")
for ($d = 7; $d -ge 0; $d--) {
  $inner = if ($d -eq 7) { "String" } else { "Deep$($d + 1)" }
  [void]$hub.AppendLine("#[derive(Default, Clone, Serialize, Deserialize, Schema)]`n#[serde(rename_all = `"camelCase`")]`npub struct Deep$d { pub id: u64, pub label: String, pub inner: Option<Box<$(if ($d -eq 7) { 'String' } else { "Deep$($d + 1)" })>>, pub items: Vec<$inner> }`n")
}
[void]$hub.AppendLine("#[derive(Default, Clone, Serialize, Deserialize, Schema)]`npub struct Page<T> { pub items: Vec<T>, pub total: u64, pub next: Option<String> }`n")
[void]$hub.AppendLine("/// Generic envelope.`n#[derive(Default, Clone, Serialize, Deserialize, Schema)]`n#[serde(rename_all = `"camelCase`")]`npub struct Envelope<T> { pub data: T, #[serde(default)] pub request_id: Option<String> }`n")
if ($Extended) {
  [void]$hub.AppendLine("use vespera::axum::{Json, http::StatusCode, response::{IntoResponse, Response}};`n")
  [void]$hub.AppendLine("#[derive(Default, Clone, Serialize, Deserialize, Schema)]`n#[serde(rename_all = `"camelCase`")]`npub struct SharedPagination { pub page: Option<u32>, pub per_page: Option<u32>, pub sort: Option<String>, #[serde(rename = `"q`")] pub query: Option<String> }`n")
  [void]$hub.AppendLine("#[derive(Default, Clone, Serialize, Deserialize, Schema)]`npub struct ItemPath { pub org_id: u64, pub id: u64 }`n")
  [void]$hub.AppendLine("#[derive(Default, Clone, Serialize, Deserialize, Schema)]`npub struct AppError { pub message: String }`nimpl IntoResponse for AppError { fn into_response(self) -> Response { (StatusCode::BAD_REQUEST, Json(self)).into_response() } }`n")
  [void]$hub.AppendLine("pub type AppResult<T> = Result<Json<T>, AppError>;`n")
}
[IO.File]::WriteAllText("$Out\src\models\mod.rs", $hub.ToString())

$per = 50
$files = [Math]::Ceiling($Routes / $per)
$modLines = New-Object Text.StringBuilder
for ($f = 0; $f -lt $files; $f++) {
  [void]$modLines.AppendLine("pub mod g$f;")
  $sb = New-Object Text.StringBuilder
  [void]$sb.AppendLine("use serde::{Deserialize, Serialize};`nuse vespera::Schema;`nuse vespera::axum::Json;`nuse crate::models::{Deep0, Envelope, Page};`n")
  if ($Extended) {
    [void]$sb.AppendLine("use vespera::Validated;`nuse vespera::axum::extract::{Path, Query};`nuse crate::models::{AppError, AppResult, ItemPath, SharedPagination};`nuse crate::models::AppResult as ApiResult;`n")
  }
  $lo = $f * $per; $hi = [Math]::Min($Routes, $lo + $per) - 1
  # Per-file extras that exercise the collector's pre-filters and the
  # request-view fixpoint / collapse: a `not_found`-style identifier (the
  # `not` + `cfg` text pre-filters), a request-only DTO (its `{Name}Input`
  # view is collapsed back onto `{Name}`), a `cfg(not(test))` / `cfg(test)`
  # twin route pair, a feature-gated route and a `#[cfg(test)] mod tests`.
  [void]$sb.AppendLine("pub fn not_found_g$f() -> &'static str { `"cannot find`" }`n")
  [void]$sb.AppendLine("#[derive(Default, Clone, Serialize, Deserialize, Schema)]`npub struct Create$f { pub name: String, pub note: Option<String>, pub tags: Vec<String> }`n")
  [void]$sb.AppendLine("#[vespera::route(post, path = `"/create$f`")]`npub async fn create$f(Json(body): Json<Create$f>) -> Json<u64> { Json(body.tags.len() as u64) }`n")
  [void]$sb.AppendLine("#[cfg(not(test))]`n#[vespera::route(get, path = `"/twin$f`")]`npub async fn twin$f() -> &'static str { `"prod`" }`n")
  [void]$sb.AppendLine("#[cfg(test)]`n#[vespera::route(get, path = `"/twin$f`")]`npub async fn twin$f() -> &'static str { `"test`" }`n")
  [void]$sb.AppendLine("#[cfg(feature = `"extra`")]`n#[vespera::route(get, path = `"/gated$f`")]`npub async fn gated$f() -> &'static str { `"gated`" }`n")
  [void]$sb.AppendLine("#[cfg(test)]`nmod tests {`n    use super::*;`n    #[test]`n    fn not_found_is_text() { assert_eq!(not_found_g$f(), `"cannot find`"); }`n}`n")
  for ($i = $lo; $i -le $hi; $i++) {
    $rule = if ($Extended) { "#[schema(min_length = 1)] " } else { "" }
    [void]$sb.AppendLine("#[derive(Default, Clone, Serialize, Deserialize, Schema)]`n#[serde(rename_all = `"camelCase`")]`npub struct Req$i { pub id: u64, $($rule)pub name: String, pub note: Option<String>, pub tags: Vec<String>, pub score: f64, pub active: bool }`n")
    $extra = ""
    if ($i % 10 -eq 0) {
      $vars = (0..11 | ForEach-Object { "V$_" }) -join ", "
      [void]$sb.AppendLine("#[derive(Default, Clone, Serialize, Deserialize, Schema)]`n#[serde(rename_all = `"snake_case`")]`npub enum Kind$i { #[default] $vars }`n")
      $extra += ", pub kind: Kind$i"
    }
    if ($i % 25 -eq 0) {
      $wide = (0..39 | ForEach-Object { "pub w$_`: String" }) -join ", "
      [void]$sb.AppendLine("#[derive(Default, Clone, Serialize, Deserialize, Schema)]`npub struct Wide$i { $wide }`n")
      $extra += ", pub wide: Wide$i"
    }
    if ($i % 30 -eq 0) {
      [void]$sb.AppendLine("#[derive(Default, Clone, Serialize, Deserialize, Schema)]`npub struct Node$i { pub id: u64, pub children: Vec<Node$i>, pub parent: Option<Box<Node$i>> }`n")
      $extra += ", pub node: Node$i"
    }
    if ($Rich) {
      # Every route (with -Rich): documented fields, serde renames / aliases /
      # defaults, #[schema(...)] constraints, a flattened member, a generic
      # instance (Page<T> / Envelope<T>) as a field and an internally tagged
      # enum with newtype-over-struct variants.
      [void]$sb.AppendLine(@"
/// Paging cursor $i.
#[derive(Default, Clone, Serialize, Deserialize, Schema)]
#[serde(rename_all = "camelCase")]
pub struct Cursor$i {
    /// Page size.
    #[schema(minimum = 1, maximum = 500)]
    pub page_size: u32,
    #[serde(default, alias = "after")]
    pub after_id: Option<String>,
}

#[derive(Default, Clone, Serialize, Deserialize, Schema)]
pub struct Circle$i { pub radius: f64 }

#[derive(Default, Clone, Serialize, Deserialize, Schema)]
pub struct Rect$i { pub w: f64, pub h: f64 }

/// Shape $i.
#[derive(Default, Clone, Serialize, Deserialize, Schema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Shape$i {
    Circle(Circle$i),
    Rect(Rect$i),
    #[default]
    #[serde(rename = "none")]
    Empty,
}

/// Rich payload $i.
#[derive(Default, Clone, Serialize, Deserialize, Schema)]
#[serde(rename_all = "camelCase")]
pub struct Rich$i {
    /// Display title.
    #[schema(min_length = 1, max_length = 64)]
    #[serde(rename = "displayTitle")]
    pub title: String,
    #[serde(flatten)]
    pub cursor: Cursor$i,
    pub page: Page<Req$i>,
    pub wrapped: Envelope<Circle$i>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shape: Option<Shape$i>,
    #[schema(min_items = 1, max_items = 8)]
    pub labels: Vec<String>,
    #[deprecated]
    pub legacy: Option<i64>,
}
"@)
      $extra += ", pub rich: Rich$i"
    }
    [void]$sb.AppendLine("#[derive(Default, Clone, Serialize, Deserialize, Schema)]`n#[serde(rename_all = `"camelCase`")]`npub struct Resp$i { pub id: u64, pub req: Req$i, pub deep: Deep0$extra }`n")
    if ($i % 20 -eq 0) {
      [void]$sb.AppendLine("vespera::schema_type!(Slim$i from crate::routes::g$f::Resp$i, pick = [`"id`", `"deep`"]);`n")
    }
    $m = @("post", "put", "get")[$i % 3]
    $shape = if ($Extended) { $i % 5 } else { 4 }
    if ($shape -eq 0) {
      [void]$sb.AppendLine("#[vespera::route(post, path = `"/r$i`")]`npub async fn h$i(Validated(Json(body)): Validated<Json<Req$i>>) -> Json<Resp$i> { Json(Resp$i { req: body, ..Default::default() }) }`n")
    } elseif ($shape -eq 1) {
      [void]$sb.AppendLine("#[vespera::route(get, path = `"/r$i`")]`npub async fn h$i(Query(page): Query<SharedPagination>) -> AppResult<Page<Resp$i>> { Ok(Json(Page::default())) }`n")
    } elseif ($shape -eq 2) {
      [void]$sb.AppendLine("#[vespera::route(get, path = `"/r$i/{org_id}/{id}`")]`npub async fn h$i(Path(item): Path<ItemPath>) -> Result<Json<Resp$i>, AppError> { Ok(Json(Resp$i::default())) }`n")
    } elseif ($shape -eq 3) {
      [void]$sb.AppendLine("#[vespera::route(put, path = `"/r$i`")]`npub async fn h$i(Query(page): Query<SharedPagination>, Json(body): Json<Req$i>) -> ApiResult<Resp$i> { Ok(Json(Resp$i { req: body, ..Default::default() })) }`n")
    } elseif ($m -eq "get") {
      [void]$sb.AppendLine("#[vespera::route(get, path = `"/r$i`")]`npub async fn h$i() -> Json<Page<Resp$i>> { Json(Page::default()) }`n")
    } else {
      [void]$sb.AppendLine("#[vespera::route($m, path = `"/r$i`")]`npub async fn h$i(Json(body): Json<Req$i>) -> Json<Resp$i> { Json(Resp$i { req: body, ..Default::default() }) }`n")
    }
  }
  [IO.File]::WriteAllText("$Out\src\routes\g$f.rs", $sb.ToString())
}
# A `#[cfg]`-gated route module: its routes reach the router as gated
# `.route(..)` statements (checked against the ungated claims).
[void]$modLines.AppendLine("#[cfg(feature = `"extra`")]`npub mod gated;")
$gated = New-Object Text.StringBuilder
for ($g = 0; $g -lt 3; $g++) {
  [void]$gated.AppendLine("#[vespera::route(get, path = `"/g$g`")]`npub async fn extra$g() -> &'static str { `"extra`" }`n")
}
[IO.File]::WriteAllText("$Out\src\routes\gated.rs", $gated.ToString())
[IO.File]::WriteAllText("$Out\src\routes\mod.rs", $modLines.ToString())

if ($Orm) {
  $models = [Math]::Max(6, [Math]::Floor($Routes / 10))
  $ormMod = New-Object Text.StringBuilder
  for ($k = 0; $k -lt $models; $k++) {
    [void]$ormMod.AppendLine("pub mod e$k;")
    [void]$ormMod.AppendLine("pub mod d$k;")
    # A one-to-one detail row per model: the model's has_one, the detail's belongs_to.
    $detail = @"
use sea_orm::entity::prelude::*;

#[sea_orm::model]
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "d$k")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    #[sea_orm(unique)]
    pub owner_id: i32,
    pub bio: String,
    #[sea_orm(belongs_to, from = "owner_id", to = "id")]
    pub owner: HasOne<super::e$k::Entity>,
}

impl ActiveModelBehavior for ActiveModel {}

vespera::schema_type!(Schema from Model, name = "D${k}Schema");
vespera::schema_type!(D${k}Brief from Model, omit = ["owner"]);
"@
    [IO.File]::WriteAllText("$Out\src\orm\d$k.rs", $detail)
    # Relation-shaped derivations: a relation_adapters card for the parent, and a
    # picked has_many (its inline relation-free type).
    $adapter = if ($k -gt 0) { "#[derive(Clone, Serialize, Deserialize, vespera::Schema)]`n#[serde(rename_all = `"camelCase`")]`npub struct ParentIn$k { pub id: i32, pub title: String }`nvespera::schema_type!(E${k}Card from Model, pick = [`"id`", `"title`", `"parent`"], relation_adapters = [(`"parent`", ParentIn$k)]);`n" } else { "" }
    $tree = if ($k -lt $models - 1) { "vespera::schema_type!(E${k}Tree from Model, pick = [`"id`", `"title`", `"children`"]);`n" } else { "" }
    $parent = if ($k -gt 0) { "    pub parent_id: i32,`n    #[sea_orm(belongs_to, from = `"parent_id`", to = `"id`")]`n    pub parent: HasOne<super::e$($k - 1)::Entity>,`n" } else { "" }
    $child = if ($k -lt $models - 1) { "    #[sea_orm(has_many)]`n    pub children: HasMany<super::e$($k + 1)::Entity>,`n" } else { "" }
    $src = @"
use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[sea_orm::model]
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "e$k")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub title: String,
    pub note: String,
    pub count: i64,
    pub label: Option<String>,
    pub flag: bool,
    #[sea_orm(default_value = "0")]
    pub rank: i32,
    pub ratio: f64,
    pub created_at: DateTimeWithTimeZone,
    #[sea_orm(has_one)]
    pub detail: HasOne<super::d$k::Entity>,
$parent$child}

impl ActiveModelBehavior for ActiveModel {}

/// Settings $k (serde defaults).
#[derive(Clone, Debug, Serialize, Deserialize, vespera::Schema)]
#[serde(rename_all = "camelCase")]
pub struct Settings$k {
    #[schema(min_length = 1, max_length = 64)]
    pub name: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    #[schema(minimum = 0, maximum = 1000)]
    pub count: i64,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub flag: bool,
    #[serde(default)]
    pub ratio: f64,
    #[serde(default)]
    pub label: Option<String>,
}
vespera::schema_type!(Settings${k}Patch from Settings$k, partial);
vespera::schema_type!(Settings${k}Pick from Settings$k, pick = ["name", "note", "count"]);
vespera::schema_type!(Settings${k}Omit from Settings$k, omit = ["ratio"]);
vespera::schema_type!(Settings${k}Form from Settings$k, multipart, omit = ["ratio"]);

vespera::schema_type!(Schema from Model, name = "E${k}Schema");
vespera::schema_type!(E${k}Pick from Model, pick = ["id", "title", "note", "count"]);
vespera::schema_type!(E${k}Omit from Model, omit = ["created_at"]);
vespera::schema_type!(E${k}Patch from Model, pick = ["title", "note", "label", "flag"], partial);
vespera::schema_type!(E${k}Create from Model, omit_default, pick = ["title", "note", "count"], add = [("request_id": String)]);
vespera::schema_type!(E${k}Snake from Model, pick = ["id", "count", "ratio"], rename_all = "snake_case");
vespera::schema_type!(E${k}WithDetail from Model, pick = ["id", "title", "detail"]);
$adapter$tree
"@
    [IO.File]::WriteAllText("$Out\src\orm\e$k.rs", $src)
  }
  [IO.File]::WriteAllText("$Out\src\orm\mod.rs", $ormMod.ToString())
}

if ($Control) {
  foreach ($f in Get-ChildItem "$Out\src" -Recurse -Filter *.rs) {
    $t = [IO.File]::ReadAllText($f.FullName)
    $keepSet = $Keep -split "," 
    if ($keepSet -notcontains "schema") { $t = $t -replace ', Schema\)\]', ')]' -replace '(?m)^use vespera::Schema;\r?\n', '' -replace '(?m)^vespera::schema_type!.*\r?\n', '' }
    if ($keepSet -notcontains "route") { $t = $t -replace '(?m)^#\[vespera::route\(.*\r?\n', '' }
    if ($keepSet -notcontains "vespera") {
      $body = "pub fn create_app() {}"
      if ($keepSet -contains "axum") {
        $chain = (0..($Routes - 1) | ForEach-Object { $m = @("post", "put", "get")[$_ % 3]; "        .route(`"/r$_`", axum::routing::$m(routes::g$([Math]::Floor($_ / 50))::h$_))" }) -join "`n"
        $body = "pub fn create_app() -> axum::Router {`n    axum::Router::new()`n$chain`n}"
      }
      $t = [regex]::Replace($t, 'pub fn create_app\(\) -> axum::Router \{\r?\n\s*vespera!\([^\r\n]*\)\r?\n\}', { param($m) $body })
    }
    [IO.File]::WriteAllText($f.FullName, $t)
  }
}
Write-Output $Out
