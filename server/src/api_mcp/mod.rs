//! Hybrid HTTP-API + MCP surface for mac-mgmt, built on `plan-ai-api-mcp`.
//!
//! Every endpoint is written once as a plain handler
//! `(pool, principal, input) -> Result<Out, ApiError>` and exposed three ways:
//! REST under `/api/v1/*` (with OpenAPI + Swagger UI), MCP tools under `/mcp`,
//! and macro-generated Dioxus `#[server]` wrappers the web UI calls.
//!
//! `endpoints` is compiled for both client and server (it holds the DTOs and
//! the `#[server]` wrappers); the registry + auth are server-only.

pub mod endpoints;

#[cfg(feature = "server")]
pub mod access;
#[cfg(feature = "server")]
pub mod auth;

#[cfg(feature = "server")]
static REGISTRY: std::sync::OnceLock<std::sync::Arc<plan_ai_api_mcp::Registry<sqlx::PgPool>>> =
    std::sync::OnceLock::new();

/// Build (once) and share the registry. Consumers beyond HTTP/MCP (e.g. the
/// chat agent's tool bridge) must dispatch from the same registry, so it
/// lives in a global instead of being rebuilt per consumer.
#[cfg(feature = "server")]
pub fn shared_registry(
    pool: sqlx::PgPool,
) -> std::sync::Arc<plan_ai_api_mcp::Registry<sqlx::PgPool>> {
    REGISTRY
        .get_or_init(|| {
            let auth = bearer_authenticator(pool.clone(), crate::config::config().zitadel_bearer.as_ref());
            std::sync::Arc::new(build_registry_with(auth))
        })
        .clone()
}

/// The shared registry, for handlers that dispatch other tools at runtime.
#[cfg(feature = "server")]
pub fn registry()
-> Result<std::sync::Arc<plan_ai_api_mcp::Registry<sqlx::PgPool>>, plan_ai_api_mcp::ApiError> {
    REGISTRY
        .get()
        .cloned()
        .ok_or_else(|| plan_ai_api_mcp::ApiError::internal("api-mcp registry not initialized"))
}

/// The management API's bearer authenticator: mac-mgmt tokens, plus Zitadel
/// access tokens of signed-in users when `[zitadel_bearer]` is configured.
#[cfg(feature = "server")]
pub fn bearer_authenticator(
    pool: sqlx::PgPool,
    zitadel: Option<&crate::config::ZitadelBearerConfig>,
) -> std::sync::Arc<auth::BearerAuthenticator> {
    let bearer = auth::BearerAuthenticator::new(auth::TokenAuthenticator::new(pool.clone()));
    let Some(z) = zitadel else {
        return std::sync::Arc::new(bearer);
    };
    let enroll = z
        .auto_create
        .then(|| auth::enrollment_for_issuer(crate::config::config().auth.as_ref(), &z.issuer));
    let users = std::sync::Arc::new(auth::ZitadelUsers::new(
        crate::web::auth::PgUserResolver::new(pool, crate::web::auth::admin_emails()),
        enroll.clone(),
    ));
    let bearer = bearer
        .with_zitadel(auth::introspection_config(z), users, None)
        .unwrap_or_else(|e| panic!("[zitadel_bearer]: {e}"));
    tracing::info!(
        issuer = %z.issuer,
        project_id = %z.project_id,
        auto_create = ?enroll.as_ref().map(|e| e.slug.as_str()),
        "management API accepts Zitadel bearer tokens"
    );
    std::sync::Arc::new(bearer)
}

/// Build the endpoint registry with mac-mgmt-token auth only (tests).
#[cfg(all(test, feature = "server"))]
pub fn build_registry(pool: sqlx::PgPool) -> plan_ai_api_mcp::Registry<sqlx::PgPool> {
    let auth = std::sync::Arc::new(auth::BearerAuthenticator::new(auth::TokenAuthenticator::new(
        pool.clone(),
    )));
    build_registry_with(auth)
}

/// Build the endpoint registry: one authenticator, every domain's endpoints.
#[cfg(feature = "server")]
pub fn build_registry_with(
    auth: std::sync::Arc<dyn plan_ai_api_mcp::Authenticator>,
) -> plan_ai_api_mcp::Registry<sqlx::PgPool> {
    use plan_ai_api_mcp::{OnItem, Registry, Risk};

    let reg = Registry::new(auth)
        .info("mac-mgmt API", env!("CARGO_PKG_VERSION"))
        .instructions(
            "mac-mgmt fleet management API. Authenticate with a Bearer token \
             (an admin token, an org-scoped api token, or — when configured — \
             a Zitadel access token of a mac-mgmt user). Tools are named \
             <resource>_<action>; list/get are read-only, create/update mutate, \
             delete is destructive.",
        );

    // Domain endpoints are registered here as they are converted from the
    // legacy dioxus #[server] functions (one module per domain under
    // `endpoints/`).
    let mut reg = reg;

    {
        let mut c = reg.resource("clusters", "cluster", "Clusters");
        c.list(
            "List clusters visible to the caller (admins: all; else clusters of the caller's orgs).",
            |pool: sqlx::PgPool, p, input: endpoints::clusters::ClusterListInput| async move {
                endpoints::clusters::cluster_list(&pool, &p, input).await
            },
        );
        c.get(
            "Get a cluster (id, name, pinned daemon version, nixpkgs commit, created_at); requires cluster read.",
            |pool: sqlx::PgPool, p, input: endpoints::clusters::ClusterGetInput| async move {
                endpoints::clusters::cluster_get(&pool, &p, input).await
            },
        );
        c.create(
            "Create a cluster with the given name (admin only).",
            |pool: sqlx::PgPool, p, input: endpoints::clusters::ClusterCreateInput| async move {
                endpoints::clusters::cluster_create(&pool, &p, input).await
            },
        )
        .admin_only();
        c.update(
            "Rename a cluster (admin only).",
            |pool: sqlx::PgPool, p, input: endpoints::clusters::ClusterUpdateInput| async move {
                endpoints::clusters::cluster_update(&pool, &p, input).await
            },
        )
        .admin_only();
        c.delete(
            "Delete a cluster and all its dependent rows (admin only).",
            |pool: sqlx::PgPool, p, input: endpoints::clusters::ClusterDeleteInput| async move {
                endpoints::clusters::cluster_delete(&pool, &p, input).await
            },
        )
        .admin_only();
        c.custom(
            "can_write",
            Risk::ReadOnly,
            OnItem::Yes,
            "Whether the caller has write access to the cluster (via org membership or admin).",
            |pool: sqlx::PgPool, p, input: endpoints::clusters::ClusterCanWriteInput| async move {
                endpoints::clusters::cluster_can_write(&pool, &p, input).await
            },
        );
        c.custom(
            "can_admin",
            Risk::ReadOnly,
            OnItem::Yes,
            "Whether the caller is an org-admin of an organization owning the cluster (or global admin).",
            |pool: sqlx::PgPool, p, input: endpoints::clusters::ClusterCanAdminInput| async move {
                endpoints::clusters::cluster_can_admin(&pool, &p, input).await
            },
        );
        c.custom(
            "pinned_rollout",
            Risk::ReadOnly,
            OnItem::No,
            "Resolve the most recent rollout id targeting the given daemon version, if any; admin only.",
            |pool: sqlx::PgPool, p, input: endpoints::clusters::PinnedRolloutInput| async move {
                endpoints::clusters::cluster_pinned_rollout(&pool, &p, input).await
            },
        );
        c.custom(
            "set_pinned_version",
            Risk::Mutating,
            OnItem::Yes,
            "Pin the cluster's daemon version (empty string clears the pin); requires cluster write.",
            |pool: sqlx::PgPool, p, input: endpoints::clusters::SetPinnedVersionInput| async move {
                endpoints::clusters::cluster_set_pinned_version(&pool, &p, input).await
            },
        );
        c.custom(
            "set_nixpkgs",
            Risk::Mutating,
            OnItem::Yes,
            "Pin the cluster's nixpkgs commit (7-40 hex chars, must not be older than the current pin; empty string clears it) and push a nixpkgs sync; requires cluster write.",
            |pool: sqlx::PgPool, p, input: endpoints::clusters::SetNixpkgsInput| async move {
                endpoints::clusters::cluster_set_nixpkgs(&pool, &p, input).await
            },
        );
        c.custom(
            "active_rollouts",
            Risk::ReadOnly,
            OnItem::Yes,
            "List rollouts currently targeting the cluster (status rolling or paused); requires cluster read.",
            |pool: sqlx::PgPool, p, input: endpoints::clusters::ActiveRolloutsInput| async move {
                endpoints::clusters::cluster_active_rollouts(&pool, &p, input).await
            },
        );
        c.custom(
            "cloud_init",
            Risk::Mutating,
            OnItem::Yes,
            "Generate a cloud-init YAML for enrolling a new machine into the cluster; mints a fresh sync token as a side effect. Requires cluster write.",
            |pool: sqlx::PgPool, p, input: endpoints::clusters::CloudInitInput| async move {
                endpoints::clusters::cluster_cloud_init(&pool, &p, input).await
            },
        );
        c.custom(
            "secrets_list",
            Risk::ReadOnly,
            OnItem::Yes,
            "List the cluster's secret names and creation times (values are never returned); requires cluster read.",
            |pool: sqlx::PgPool, p, input: endpoints::clusters::SecretsListInput| async move {
                endpoints::clusters::cluster_secrets_list(&pool, &p, input).await
            },
        );
        c.custom(
            "secret_create",
            Risk::Mutating,
            OnItem::Yes,
            "Create a cluster secret (stored encrypted, referenced from config as secret:<name>) and push a config sync; requires cluster write.",
            |pool: sqlx::PgPool, p, input: endpoints::clusters::SecretCreateInput| async move {
                endpoints::clusters::cluster_secret_create(&pool, &p, input).await
            },
        );
        c.custom(
            "secret_update",
            Risk::Mutating,
            OnItem::Yes,
            "Replace the value of an existing cluster secret and push a config sync; requires cluster write.",
            |pool: sqlx::PgPool, p, input: endpoints::clusters::SecretUpdateInput| async move {
                endpoints::clusters::cluster_secret_update(&pool, &p, input).await
            },
        );
        c.custom(
            "secret_delete",
            Risk::Destructive,
            OnItem::Yes,
            "Delete a cluster secret by name and push a config sync; requires cluster write.",
            |pool: sqlx::PgPool, p, input: endpoints::clusters::SecretDeleteInput| async move {
                endpoints::clusters::cluster_secret_delete(&pool, &p, input).await
            },
        );
        c.custom(
            "packages_manual",
            Risk::ReadOnly,
            OnItem::Yes,
            "List the cluster's manually added nix packages (row id + package name); requires cluster read.",
            |pool: sqlx::PgPool, p, input: endpoints::clusters::ManualPackagesInput| async move {
                endpoints::clusters::cluster_packages_manual(&pool, &p, input).await
            },
        );
        c.custom(
            "package_add",
            Risk::Mutating,
            OnItem::Yes,
            "Add a manual nix package to the cluster (idempotent) and push a package sync; requires cluster write.",
            |pool: sqlx::PgPool, p, input: endpoints::clusters::PackageAddInput| async move {
                endpoints::clusters::cluster_package_add(&pool, &p, input).await
            },
        );
        c.custom(
            "package_remove",
            Risk::Mutating,
            OnItem::Yes,
            "Remove a manual package (by its packages_manual row id) from the cluster and push a package sync; requires cluster write.",
            |pool: sqlx::PgPool, p, input: endpoints::clusters::PackageRemoveInput| async move {
                endpoints::clusters::cluster_package_remove(&pool, &p, input).await
            },
        );
        c.custom(
            "packages_all",
            Risk::ReadOnly,
            OnItem::Yes,
            "List every nix package the cluster installs, with sources (manual, mcp:<slug>, skill:<slug>); requires cluster read.",
            |pool: sqlx::PgPool, p, input: endpoints::clusters::AllPackagesInput| async move {
                endpoints::clusters::cluster_packages_all(&pool, &p, input).await
            },
        );
        c.custom(
            "healer_settings_get",
            Risk::ReadOnly,
            OnItem::Yes,
            "Get the cluster's healer override settings plus the selectable model list; requires cluster read.",
            |pool: sqlx::PgPool, p, input: endpoints::clusters::HealerSettingsInput| async move {
                endpoints::clusters::cluster_healer_settings_get(&pool, &p, input).await
            },
        );
        c.custom(
            "healer_settings_set",
            Risk::Mutating,
            OnItem::Yes,
            "Upsert the cluster's healer override settings (enable override, auto-trigger/approve, models); requires cluster write.",
            |pool: sqlx::PgPool, p, input: endpoints::clusters::HealerSettingsSetInput| async move {
                endpoints::clusters::cluster_healer_settings_set(&pool, &p, input).await
            },
        );
        c.custom(
            "config_get",
            Risk::ReadOnly,
            OnItem::Yes,
            "Get the cluster's current config: the latest saved config revision, migrated to the current schema (null if none saved yet); requires cluster read.",
            |pool: sqlx::PgPool, p, input: endpoints::clusters::ConfigGetInput| async move {
                endpoints::clusters::cluster_config_get(&pool, &p, input).await
            },
        );
        c.custom(
            "config_save",
            Risk::Mutating,
            OnItem::Yes,
            "Persist a new cluster config revision from a JSON string (migrated, then validated against the ClusterConfig schema) and push a config sync to the cluster's daemons; requires cluster write.",
            |pool: sqlx::PgPool, p, input: endpoints::clusters::ConfigSaveInput| async move {
                endpoints::clusters::cluster_config_save(&pool, &p, input).await
            },
        );
        c.custom(
            "config_schema",
            Risk::ReadOnly,
            OnItem::No,
            "JSON Schema describing the ClusterConfig document (what config_save accepts); any authenticated caller.",
            |pool: sqlx::PgPool, p, input: endpoints::clusters::ConfigSchemaInput| async move {
                endpoints::clusters::cluster_config_schema(&pool, &p, input).await
            },
        );
        c.custom(
            "config_history",
            Risk::ReadOnly,
            OnItem::Yes,
            "List the cluster's 50 most recent config revisions (revision id + created_at), newest first; requires cluster read.",
            |pool: sqlx::PgPool, p, input: endpoints::clusters::ConfigHistoryInput| async move {
                endpoints::clusters::cluster_config_history(&pool, &p, input).await
            },
        );
        c.custom(
            "config_diff",
            Risk::ReadOnly,
            OnItem::No,
            "Line-by-line diff between two config revisions (by cluster_configs revision ids, e.g. from config_history), returned as tagged lines (equal/insert/delete); requires read access to the revisions' cluster.",
            |pool: sqlx::PgPool, p, input: endpoints::clusters::ConfigDiffInput| async move {
                endpoints::clusters::cluster_config_diff(&pool, &p, input).await
            },
        );
    }

    {
        let mut o = reg.resource("organizations", "organization", "Organizations");
        o.list(
            "List all organizations with member and cluster counts (admin only).",
            |pool: sqlx::PgPool, p, input: endpoints::organizations::OrgListInput| async move {
                endpoints::organizations::organization_list(&pool, &p, input).await
            },
        )
        .admin_only();
        o.get(
            "Get an organization (name, created_at); requires org membership or admin.",
            |pool: sqlx::PgPool, p, input: endpoints::organizations::OrgGetInput| async move {
                endpoints::organizations::organization_get(&pool, &p, input).await
            },
        );
        o.create(
            "Create an organization with the given name; returns the new org id (admin only).",
            |pool: sqlx::PgPool, p, input: endpoints::organizations::OrgCreateInput| async move {
                endpoints::organizations::organization_create(&pool, &p, input).await
            },
        )
        .admin_only();
        o.update(
            "Rename an organization (org-admin or global admin).",
            |pool: sqlx::PgPool, p, input: endpoints::organizations::OrgUpdateInput| async move {
                endpoints::organizations::organization_update(&pool, &p, input).await
            },
        );
        o.delete(
            "Delete an organization and its memberships, cluster links and tokens (admin only).",
            |pool: sqlx::PgPool, p, input: endpoints::organizations::OrgDeleteInput| async move {
                endpoints::organizations::organization_delete(&pool, &p, input).await
            },
        )
        .admin_only();
        o.custom(
            "permissions",
            Risk::ReadOnly,
            OnItem::Yes,
            "What the caller can do on the organization: global-admin and org-admin flags.",
            |pool: sqlx::PgPool, p, input: endpoints::organizations::OrgPermissionsInput| async move {
                endpoints::organizations::organization_permissions(&pool, &p, input).await
            },
        );
        o.custom(
            "members",
            Risk::ReadOnly,
            OnItem::Yes,
            "List the organization's members (user id, email, name, role); requires org membership or admin.",
            |pool: sqlx::PgPool, p, input: endpoints::organizations::OrgMembersInput| async move {
                endpoints::organizations::organization_members(&pool, &p, input).await
            },
        );
        o.custom(
            "member_add",
            Risk::Mutating,
            OnItem::Yes,
            "Add a user to the organization with role admin, write or read; requires org-admin.",
            |pool: sqlx::PgPool, p, input: endpoints::organizations::OrgMemberAddInput| async move {
                endpoints::organizations::organization_member_add(&pool, &p, input).await
            },
        );
        o.custom(
            "member_remove",
            Risk::Mutating,
            OnItem::Yes,
            "Remove a user from the organization; requires org-admin.",
            |pool: sqlx::PgPool, p, input: endpoints::organizations::OrgMemberRemoveInput| async move {
                endpoints::organizations::organization_member_remove(&pool, &p, input).await
            },
        );
        o.custom(
            "member_set_role",
            Risk::Mutating,
            OnItem::Yes,
            "Change a member's role in the organization (admin, write or read); requires org-admin.",
            |pool: sqlx::PgPool, p, input: endpoints::organizations::OrgMemberSetRoleInput| async move {
                endpoints::organizations::organization_member_set_role(&pool, &p, input).await
            },
        );
        o.custom(
            "clusters",
            Risk::ReadOnly,
            OnItem::Yes,
            "List the clusters linked to the organization; requires org membership or admin.",
            |pool: sqlx::PgPool, p, input: endpoints::organizations::OrgClustersInput| async move {
                endpoints::organizations::organization_clusters(&pool, &p, input).await
            },
        );
        o.custom(
            "cluster_add",
            Risk::Mutating,
            OnItem::Yes,
            "Link a cluster to the organization, granting the org's members access to it (admin only).",
            |pool: sqlx::PgPool, p, input: endpoints::organizations::OrgClusterAddInput| async move {
                endpoints::organizations::organization_cluster_add(&pool, &p, input).await
            },
        )
        .admin_only();
        o.custom(
            "cluster_remove",
            Risk::Mutating,
            OnItem::Yes,
            "Unlink a cluster from the organization, revoking the org's access to it (admin only).",
            |pool: sqlx::PgPool, p, input: endpoints::organizations::OrgClusterRemoveInput| async move {
                endpoints::organizations::organization_cluster_remove(&pool, &p, input).await
            },
        )
        .admin_only();
        o.custom(
            "available_users",
            Risk::ReadOnly,
            OnItem::Yes,
            "List users that are not yet members of the organization (picker for member_add); requires org-admin.",
            |pool: sqlx::PgPool, p, input: endpoints::organizations::OrgAvailableUsersInput| async move {
                endpoints::organizations::organization_available_users(&pool, &p, input).await
            },
        );
        o.custom(
            "available_clusters",
            Risk::ReadOnly,
            OnItem::Yes,
            "List clusters not yet linked to the organization (picker for cluster_add); admin only.",
            |pool: sqlx::PgPool, p, input: endpoints::organizations::OrgAvailableClustersInput| async move {
                endpoints::organizations::organization_available_clusters(&pool, &p, input).await
            },
        )
        .admin_only();
        o.custom(
            "tokens_list",
            Risk::ReadOnly,
            OnItem::Yes,
            "List the organization's API tokens (label, kind, revoked, expiry; never the token value); requires org-admin.",
            |pool: sqlx::PgPool, p, input: endpoints::organizations::OrgTokensListInput| async move {
                endpoints::organizations::organization_tokens_list(&pool, &p, input).await
            },
        );
        o.custom(
            "token_create",
            Risk::Mutating,
            OnItem::Yes,
            "Create an org-scoped API token with a label and optional expiry (seconds from now). Returns the plaintext token, shown only this once — store it securely, it cannot be retrieved again. Requires org-admin.",
            |pool: sqlx::PgPool, p, input: endpoints::organizations::OrgTokenCreateInput| async move {
                endpoints::organizations::organization_token_create(&pool, &p, input).await
            },
        );
        o.custom(
            "token_revoke",
            Risk::Mutating,
            OnItem::Yes,
            "Revoke an organization API token (irreversible); requires org-admin.",
            |pool: sqlx::PgPool, p, input: endpoints::organizations::OrgTokenRevokeInput| async move {
                endpoints::organizations::organization_token_revoke(&pool, &p, input).await
            },
        );
    }

    {
        let mut u = reg.resource("users", "user", "Users");
        u.list(
            "List all users with admin flag and organization names (admin only).",
            |pool: sqlx::PgPool, p, input: endpoints::users::UserListInput| async move {
                endpoints::users::user_list(&pool, &p, input).await
            },
        )
        .admin_only();
        u.get(
            "Get a user (email, name, admin flag, created_at); admin only.",
            |pool: sqlx::PgPool, p, input: endpoints::users::UserGetInput| async move {
                endpoints::users::user_get(&pool, &p, input).await
            },
        )
        .admin_only();
        u.create(
            "Create a user with email, display name and optional global-admin flag; returns the new user id (admin only).",
            |pool: sqlx::PgPool, p, input: endpoints::users::UserCreateInput| async move {
                endpoints::users::user_create(&pool, &p, input).await
            },
        )
        .admin_only();
        u.delete(
            "Delete a user and their org memberships (admin only; you cannot delete yourself).",
            |pool: sqlx::PgPool, p, input: endpoints::users::UserDeleteInput| async move {
                endpoints::users::user_delete(&pool, &p, input).await
            },
        )
        .admin_only();
        u.custom(
            "set_admin",
            Risk::Mutating,
            OnItem::Yes,
            "Grant or revoke a user's global-admin status (admin only; you cannot revoke your own).",
            |pool: sqlx::PgPool, p, input: endpoints::users::UserSetAdminInput| async move {
                endpoints::users::user_set_admin(&pool, &p, input).await
            },
        )
        .admin_only();
        u.custom(
            "orgs",
            Risk::ReadOnly,
            OnItem::Yes,
            "List the organizations the user belongs to, with their role in each; admin only.",
            |pool: sqlx::PgPool, p, input: endpoints::users::UserOrgsInput| async move {
                endpoints::users::user_orgs(&pool, &p, input).await
            },
        )
        .admin_only();
        u.custom(
            "available_orgs",
            Risk::ReadOnly,
            OnItem::Yes,
            "List organizations the user is not yet a member of (picker for org_add); admin only.",
            |pool: sqlx::PgPool, p, input: endpoints::users::UserAvailableOrgsInput| async move {
                endpoints::users::user_available_orgs(&pool, &p, input).await
            },
        )
        .admin_only();
        u.custom(
            "org_add",
            Risk::Mutating,
            OnItem::Yes,
            "Add the user to an organization with role admin, write or read (idempotent); admin only.",
            |pool: sqlx::PgPool, p, input: endpoints::users::UserOrgAddInput| async move {
                endpoints::users::user_org_add(&pool, &p, input).await
            },
        )
        .admin_only();
        u.custom(
            "org_remove",
            Risk::Mutating,
            OnItem::Yes,
            "Remove the user from an organization; admin only.",
            |pool: sqlx::PgPool, p, input: endpoints::users::UserOrgRemoveInput| async move {
                endpoints::users::user_org_remove(&pool, &p, input).await
            },
        )
        .admin_only();
    }

    {
        let mut t = reg.resource("tokens", "token", "Tokens");
        t.custom(
            "sync_list",
            Risk::ReadOnly,
            OnItem::No,
            "List a cluster's sync tokens (label, revoked, expiry; never the token value); requires cluster read.",
            |pool: sqlx::PgPool, p, input: endpoints::tokens::SyncTokensListInput| async move {
                endpoints::tokens::token_sync_list(&pool, &p, input).await
            },
        );
        t.custom(
            "sync_create",
            Risk::Mutating,
            OnItem::No,
            "Create a cluster sync token (daemon enrollment/sync) with a label and optional expiry (seconds from now). Returns the plaintext token, shown only this once — store it securely, it cannot be retrieved again. Requires cluster write.",
            |pool: sqlx::PgPool, p, input: endpoints::tokens::SyncTokenCreateInput| async move {
                endpoints::tokens::token_sync_create(&pool, &p, input).await
            },
        );
        t.custom(
            "sync_revoke",
            Risk::Mutating,
            OnItem::Yes,
            "Revoke a cluster sync token (irreversible); requires write access to the owning cluster.",
            |pool: sqlx::PgPool, p, input: endpoints::tokens::SyncTokenRevokeInput| async move {
                endpoints::tokens::token_sync_revoke(&pool, &p, input).await
            },
        );
        t.custom(
            "setting_list",
            Risk::ReadOnly,
            OnItem::No,
            "List a cluster's setting tokens (label, revoked, expiry; never the token value); requires cluster read.",
            |pool: sqlx::PgPool, p, input: endpoints::tokens::SettingTokensListInput| async move {
                endpoints::tokens::token_setting_list(&pool, &p, input).await
            },
        );
        t.custom(
            "setting_create",
            Risk::Mutating,
            OnItem::No,
            "Create a cluster setting token with a label and optional expiry (seconds from now). Returns the plaintext token, shown only this once — store it securely, it cannot be retrieved again. Requires cluster write.",
            |pool: sqlx::PgPool, p, input: endpoints::tokens::SettingTokenCreateInput| async move {
                endpoints::tokens::token_setting_create(&pool, &p, input).await
            },
        );
        t.custom(
            "setting_revoke",
            Risk::Mutating,
            OnItem::Yes,
            "Revoke a cluster setting token (irreversible); requires write access to the owning cluster.",
            |pool: sqlx::PgPool, p, input: endpoints::tokens::SettingTokenRevokeInput| async move {
                endpoints::tokens::token_setting_revoke(&pool, &p, input).await
            },
        );
        t.custom(
            "admin_list",
            Risk::ReadOnly,
            OnItem::No,
            "List global admin tokens (label, revoked, expiry; never the token value); admin only.",
            |pool: sqlx::PgPool, p, input: endpoints::tokens::AdminTokensListInput| async move {
                endpoints::tokens::token_admin_list(&pool, &p, input).await
            },
        )
        .admin_only();
        t.custom(
            "admin_create",
            Risk::Mutating,
            OnItem::No,
            "Create a global admin token with a label and optional expiry (seconds from now). Returns the plaintext token, shown only this once — store it securely, it cannot be retrieved again. Admin only.",
            |pool: sqlx::PgPool, p, input: endpoints::tokens::AdminTokenCreateInput| async move {
                endpoints::tokens::token_admin_create(&pool, &p, input).await
            },
        )
        .admin_only();
        t.custom(
            "admin_revoke",
            Risk::Mutating,
            OnItem::Yes,
            "Revoke a global admin token (irreversible); admin only.",
            |pool: sqlx::PgPool, p, input: endpoints::tokens::AdminTokenRevokeInput| async move {
                endpoints::tokens::token_admin_revoke(&pool, &p, input).await
            },
        )
        .admin_only();
        t.custom(
            "federation_list",
            Risk::ReadOnly,
            OnItem::No,
            "List federation tokens (label, revoked, expiry; never the token value); admin only.",
            |pool: sqlx::PgPool, p, input: endpoints::tokens::FederationTokensListInput| async move {
                endpoints::tokens::token_federation_list(&pool, &p, input).await
            },
        )
        .admin_only();
        t.custom(
            "federation_create",
            Risk::Mutating,
            OnItem::No,
            "Create a federation token (fed_-prefixed) with a label and optional expiry (seconds from now). Returns the plaintext token, shown only this once — store it securely, it cannot be retrieved again. Admin only.",
            |pool: sqlx::PgPool, p, input: endpoints::tokens::FederationTokenCreateInput| async move {
                endpoints::tokens::token_federation_create(&pool, &p, input).await
            },
        )
        .admin_only();
        t.custom(
            "federation_revoke",
            Risk::Mutating,
            OnItem::Yes,
            "Revoke a federation token (irreversible); admin only.",
            |pool: sqlx::PgPool, p, input: endpoints::tokens::FederationTokenRevokeInput| async move {
                endpoints::tokens::token_federation_revoke(&pool, &p, input).await
            },
        )
        .admin_only();
        t.custom(
            "list_all",
            Risk::ReadOnly,
            OnItem::No,
            "List every token across the system with its kind and resolved org/cluster scope (never the token value); admin only.",
            |pool: sqlx::PgPool, p, input: endpoints::tokens::AllTokensListInput| async move {
                endpoints::tokens::token_list_all(&pool, &p, input).await
            },
        )
        .admin_only();
        t.custom(
            "revoke_any",
            Risk::Mutating,
            OnItem::Yes,
            "Revoke any token by id, regardless of kind or scope (irreversible); admin only.",
            |pool: sqlx::PgPool, p, input: endpoints::tokens::AnyTokenRevokeInput| async move {
                endpoints::tokens::token_revoke_any(&pool, &p, input).await
            },
        )
        .admin_only();
    }

    {
        let mut s = reg.resource("ssh_keys", "ssh_key", "SSH keys");
        s.list(
            "List a cluster's authorized SSH public keys (fingerprint + comment); requires cluster read.",
            |pool: sqlx::PgPool, p, input: endpoints::certificates::SshKeysListInput| async move {
                endpoints::certificates::ssh_key_list(&pool, &p, input).await
            },
        );
        s.create(
            "Add an OpenSSH public key to a cluster and push an SSH-key sync; requires org-admin of an owning organization.",
            |pool: sqlx::PgPool, p, input: endpoints::certificates::SshKeyAddInput| async move {
                endpoints::certificates::ssh_key_add(&pool, &p, input).await
            },
        );
        s.delete(
            "Remove an SSH key from its cluster and push an SSH-key sync; requires org-admin of an owning organization.",
            |pool: sqlx::PgPool, p, input: endpoints::certificates::SshKeyRemoveInput| async move {
                endpoints::certificates::ssh_key_remove(&pool, &p, input).await
            },
        );
    }

    {
        let mut c = reg.resource("certificates", "certificate", "Client certificates");
        c.custom(
            "cluster_certs_list",
            Risk::ReadOnly,
            OnItem::No,
            "List a cluster's client certificates (fingerprint + label); requires cluster read.",
            |pool: sqlx::PgPool, p, input: endpoints::certificates::ClusterCertsListInput| async move {
                endpoints::certificates::cert_cluster_list(&pool, &p, input).await
            },
        );
        c.custom(
            "cluster_cert_add",
            Risk::Mutating,
            OnItem::No,
            "Add a client certificate to a cluster, by PEM (fingerprint derived) or bare fingerprint; requires org-admin of an owning organization.",
            |pool: sqlx::PgPool, p, input: endpoints::certificates::ClusterCertAddInput| async move {
                endpoints::certificates::cert_cluster_add(&pool, &p, input).await
            },
        );
        c.custom(
            "cluster_cert_remove",
            Risk::Destructive,
            OnItem::Yes,
            "Remove a client certificate from its cluster; requires org-admin of an owning organization.",
            |pool: sqlx::PgPool, p, input: endpoints::certificates::ClusterCertRemoveInput| async move {
                endpoints::certificates::cert_cluster_remove(&pool, &p, input).await
            },
        );
        c.custom(
            "cluster_cas_list",
            Risk::ReadOnly,
            OnItem::No,
            "List a cluster's client CAs (fingerprint + label); requires cluster read.",
            |pool: sqlx::PgPool, p, input: endpoints::certificates::ClusterCasListInput| async move {
                endpoints::certificates::ca_cluster_list(&pool, &p, input).await
            },
        );
        c.custom(
            "cluster_ca_add",
            Risk::Mutating,
            OnItem::No,
            "Add a client CA certificate (PEM) to a cluster; requires org-admin of an owning organization.",
            |pool: sqlx::PgPool, p, input: endpoints::certificates::ClusterCaAddInput| async move {
                endpoints::certificates::ca_cluster_add(&pool, &p, input).await
            },
        );
        c.custom(
            "cluster_ca_remove",
            Risk::Destructive,
            OnItem::Yes,
            "Remove a client CA from its cluster; requires org-admin of an owning organization.",
            |pool: sqlx::PgPool, p, input: endpoints::certificates::ClusterCaRemoveInput| async move {
                endpoints::certificates::ca_cluster_remove(&pool, &p, input).await
            },
        );
        c.custom(
            "org_certs_list",
            Risk::ReadOnly,
            OnItem::No,
            "List an organization's client certificates (fingerprint + label); requires org membership or admin.",
            |pool: sqlx::PgPool, p, input: endpoints::certificates::OrgCertsListInput| async move {
                endpoints::certificates::cert_org_list(&pool, &p, input).await
            },
        );
        c.custom(
            "org_cert_add",
            Risk::Mutating,
            OnItem::No,
            "Add a client certificate to an organization, by PEM (fingerprint derived) or bare fingerprint; requires org-admin.",
            |pool: sqlx::PgPool, p, input: endpoints::certificates::OrgCertAddInput| async move {
                endpoints::certificates::cert_org_add(&pool, &p, input).await
            },
        );
        c.custom(
            "org_cert_remove",
            Risk::Destructive,
            OnItem::Yes,
            "Remove a client certificate from an organization; requires org-admin.",
            |pool: sqlx::PgPool, p, input: endpoints::certificates::OrgCertRemoveInput| async move {
                endpoints::certificates::cert_org_remove(&pool, &p, input).await
            },
        );
        c.custom(
            "org_cas_list",
            Risk::ReadOnly,
            OnItem::No,
            "List an organization's client CAs (fingerprint + label); requires org membership or admin.",
            |pool: sqlx::PgPool, p, input: endpoints::certificates::OrgCasListInput| async move {
                endpoints::certificates::ca_org_list(&pool, &p, input).await
            },
        );
        c.custom(
            "org_ca_add",
            Risk::Mutating,
            OnItem::No,
            "Add a client CA certificate (PEM) to an organization; requires org-admin.",
            |pool: sqlx::PgPool, p, input: endpoints::certificates::OrgCaAddInput| async move {
                endpoints::certificates::ca_org_add(&pool, &p, input).await
            },
        );
        c.custom(
            "org_ca_remove",
            Risk::Destructive,
            OnItem::Yes,
            "Remove a client CA from an organization; requires org-admin.",
            |pool: sqlx::PgPool, p, input: endpoints::certificates::OrgCaRemoveInput| async move {
                endpoints::certificates::ca_org_remove(&pool, &p, input).await
            },
        );
        c.custom(
            "admin_certs_list",
            Risk::ReadOnly,
            OnItem::No,
            "List server-wide (admin-scope) client certificates (fingerprint + label); admin only.",
            |pool: sqlx::PgPool, p, input: endpoints::certificates::AdminCertsListInput| async move {
                endpoints::certificates::cert_admin_list(&pool, &p, input).await
            },
        )
        .admin_only();
        c.custom(
            "admin_cert_add",
            Risk::Mutating,
            OnItem::No,
            "Add a server-wide (admin-scope) client certificate, by PEM (fingerprint derived) or bare fingerprint; admin only.",
            |pool: sqlx::PgPool, p, input: endpoints::certificates::AdminCertAddInput| async move {
                endpoints::certificates::cert_admin_add(&pool, &p, input).await
            },
        )
        .admin_only();
        c.custom(
            "admin_cert_remove",
            Risk::Destructive,
            OnItem::Yes,
            "Remove a server-wide (admin-scope) client certificate; admin only.",
            |pool: sqlx::PgPool, p, input: endpoints::certificates::AdminCertRemoveInput| async move {
                endpoints::certificates::cert_admin_remove(&pool, &p, input).await
            },
        )
        .admin_only();
        c.custom(
            "admin_cas_list",
            Risk::ReadOnly,
            OnItem::No,
            "List server-wide (admin-scope) client CAs (fingerprint + label); admin only.",
            |pool: sqlx::PgPool, p, input: endpoints::certificates::AdminCasListInput| async move {
                endpoints::certificates::ca_admin_list(&pool, &p, input).await
            },
        )
        .admin_only();
        c.custom(
            "admin_ca_add",
            Risk::Mutating,
            OnItem::No,
            "Add a server-wide (admin-scope) client CA certificate (PEM); admin only.",
            |pool: sqlx::PgPool, p, input: endpoints::certificates::AdminCaAddInput| async move {
                endpoints::certificates::ca_admin_add(&pool, &p, input).await
            },
        )
        .admin_only();
        c.custom(
            "admin_ca_remove",
            Risk::Destructive,
            OnItem::Yes,
            "Remove a server-wide (admin-scope) client CA; admin only.",
            |pool: sqlx::PgPool, p, input: endpoints::certificates::AdminCaRemoveInput| async move {
                endpoints::certificates::ca_admin_remove(&pool, &p, input).await
            },
        )
        .admin_only();
    }

    {
        use endpoints::daemon_versions::*;

    let mut d = reg.resource("daemon_versions", "daemon_version", "Daemon versions");
    d.list(
        "List all daemon versions known to the server (version string and when it was first seen), newest version first. Admin only.",
        |pool: sqlx::PgPool, p, input: DaemonVersionsListInput| async move {
            daemon_version_list(&pool, &p, input).await
        },
    )
    .admin_only();
    d.custom(
        "sync_from_xzar",
        Risk::Mutating,
        OnItem::No,
        "Sync the daemon-version catalog from the xzar binary cache: fetch all daemon/{version}/{system} pins, add newly published versions and remove versions that no longer have a pin. Returns created/removed counts. Admin only.",
        |pool: sqlx::PgPool, p, input: DaemonVersionsSyncInput| async move {
            daemon_version_sync_from_xzar(&pool, &p, input).await
        },
    )
    .admin_only();
    d.custom(
        "store_paths",
        Risk::ReadOnly,
        OnItem::No,
        "Resolve the per-system Nix store paths for one daemon version, live from xzar (system + /nix/store path per supported platform). Admin only.",
        |pool: sqlx::PgPool, p, input: DaemonStorePathsInput| async move {
            daemon_version_store_paths(&pool, &p, input).await
        },
    )
    .admin_only();
    d.custom(
        "clusters_on",
        Risk::ReadOnly,
        OnItem::No,
        "List clusters that have daemon instances currently heartbeating the given version, with instance counts. Admin only.",
        |pool: sqlx::PgPool, p, input: ClustersOnVersionInput| async move {
            daemon_version_clusters_on(&pool, &p, input).await
        },
    )
    .admin_only();
    d.custom(
        "clusters_pinned",
        Risk::ReadOnly,
        OnItem::No,
        "List clusters whose daemon version is pinned to the given version. Admin only.",
        |pool: sqlx::PgPool, p, input: ClustersPinnedToInput| async move {
            daemon_version_clusters_pinned(&pool, &p, input).await
        },
    )
    .admin_only();
    d.custom(
        "rollouts",
        Risk::ReadOnly,
        OnItem::No,
        "List rollouts targeting the given daemon version (id, status, created_at), newest first. Admin only.",
        |pool: sqlx::PgPool, p, input: RolloutsForVersionInput| async move {
            daemon_version_rollouts(&pool, &p, input).await
        },
    )
    .admin_only();
    }
    {
        use endpoints::skills::*;

    {
        let mut s = reg.resource("skills", "skill", "Skills");
        s.list(
            "List the skill catalog: local skills plus remote skills from enabled skill centers (admin only).",
            |pool: sqlx::PgPool, p, input: SkillListInput| async move {
                skill_list(&pool, &p, input).await
            },
        )
        .admin_only();
        s.get(
            "Get a local skill (slug, name, description, hidden flag, created_at); admin only.",
            |pool: sqlx::PgPool, p, input: SkillGetInput| async move {
                skill_get(&pool, &p, input).await
            },
        )
        .admin_only();
        s.update(
            "Update a skill's name, description and public-catalog visibility, then push a federation sync (admin only).",
            |pool: sqlx::PgPool, p, input: SkillUpdateInput| async move {
                skill_update(&pool, &p, input).await
            },
        )
        .admin_only();
        s.custom(
            "sync_from_xzar",
            Risk::Mutating,
            OnItem::No,
            "Sync skills and channels from xzar pins: upsert skill/{slug}/{channel} pins, remove vanished channels/skills (admin only).",
            |pool: sqlx::PgPool, p, input: SkillSyncInput| async move {
                skill_sync_from_xzar(&pool, &p, input).await
            },
        )
        .admin_only();
        s.custom(
            "channels",
            Risk::ReadOnly,
            OnItem::Yes,
            "List a skill's channels (synced from xzar), including their nix packages; admin only.",
            |pool: sqlx::PgPool, p, input: SkillChannelsInput| async move {
                skill_channels(&pool, &p, input).await
            },
        )
        .admin_only();
        s.custom(
            "channel_paths",
            Risk::ReadOnly,
            OnItem::Yes,
            "Resolve per-channel nix store paths (by architecture) for a skill from xzar pins; admin only.",
            |pool: sqlx::PgPool, p, input: ChannelPathsInput| async move {
                skill_channel_paths(&pool, &p, input).await
            },
        )
        .admin_only();
        s.custom(
            "channel_mcp_deps",
            Risk::ReadOnly,
            OnItem::No,
            "List a skill channel's MCP server dependencies (dep row id, MCP server id + slug); admin only.",
            |pool: sqlx::PgPool, p, input: ChannelMcpDepsInput| async move {
                skill_channel_mcp_deps(&pool, &p, input).await
            },
        )
        .admin_only();
        s.custom(
            "mcp_server_options",
            Risk::ReadOnly,
            OnItem::No,
            "List all MCP servers (picker for channel_mcp_dep_add); admin only.",
            |pool: sqlx::PgPool, p, input: McpServerOptionsInput| async move {
                skill_mcp_server_options(&pool, &p, input).await
            },
        )
        .admin_only();
        s.custom(
            "channel_mcp_dep_add",
            Risk::Mutating,
            OnItem::No,
            "Add an MCP server dependency to a skill channel (idempotent) and push a federation sync; admin only.",
            |pool: sqlx::PgPool, p, input: ChannelMcpDepAddInput| async move {
                skill_channel_mcp_dep_add(&pool, &p, input).await
            },
        )
        .admin_only();
        s.custom(
            "channel_mcp_dep_remove",
            Risk::Mutating,
            OnItem::No,
            "Remove an MCP server dependency (by its skill_mcp_dependencies row id) and push a federation sync; admin only.",
            |pool: sqlx::PgPool, p, input: ChannelMcpDepRemoveInput| async move {
                skill_channel_mcp_dep_remove(&pool, &p, input).await
            },
        )
        .admin_only();
        s.custom(
            "channel_nix_packages",
            Risk::ReadOnly,
            OnItem::No,
            "List the nix packages attached to a skill channel; admin only.",
            |pool: sqlx::PgPool, p, input: ChannelNixPackagesInput| async move {
                skill_channel_nix_packages(&pool, &p, input).await
            },
        )
        .admin_only();
        s.custom(
            "channel_nix_package_add",
            Risk::Mutating,
            OnItem::No,
            "Add a nix package to a skill channel (idempotent) and push federation + skill-channel syncs; admin only.",
            |pool: sqlx::PgPool, p, input: ChannelNixPackageAddInput| async move {
                skill_channel_nix_package_add(&pool, &p, input).await
            },
        )
        .admin_only();
        s.custom(
            "channel_nix_package_remove",
            Risk::Mutating,
            OnItem::No,
            "Remove a nix package from a skill channel and push federation + skill-channel syncs; admin only.",
            |pool: sqlx::PgPool, p, input: ChannelNixPackageRemoveInput| async move {
                skill_channel_nix_package_remove(&pool, &p, input).await
            },
        )
        .admin_only();
        s.custom(
            "cluster_list",
            Risk::ReadOnly,
            OnItem::No,
            "List a cluster's directly assigned skills (local and remote, with skill-center source); requires cluster read.",
            |pool: sqlx::PgPool, p, input: ClusterSkillsListInput| async move {
                cluster_skill_list(&pool, &p, input).await
            },
        );
        s.custom(
            "cluster_bundle_skills",
            Risk::ReadOnly,
            OnItem::No,
            "List the skills a cluster gets via its assigned bundles, flagging those overwritten by direct assignments; requires cluster read.",
            |pool: sqlx::PgPool, p, input: ClusterBundleSkillsInput| async move {
                cluster_bundle_skills(&pool, &p, input).await
            },
        );
        s.custom(
            "cluster_add",
            Risk::Mutating,
            OnItem::No,
            "Assign a skill to a cluster — local (skill_channel_id) or remote (skill_center_id + remote_id + slug + channel) — and push a skill sync; requires cluster write.",
            |pool: sqlx::PgPool, p, input: ClusterSkillAddInput| async move {
                cluster_skill_add(&pool, &p, input).await
            },
        );
        s.custom(
            "cluster_remove",
            Risk::Mutating,
            OnItem::No,
            "Remove a skill assignment from its cluster (by cluster_skills row id) and push a skill sync; requires write access to the owning cluster.",
            |pool: sqlx::PgPool, p, input: ClusterSkillRemoveInput| async move {
                cluster_skill_remove(&pool, &p, input).await
            },
        );
        s.custom(
            "channel_options",
            Risk::ReadOnly,
            OnItem::No,
            "List local skill channels of visible skills (picker for cluster_add / bundle item_add), excluding hide_from_public_catalog skills; any authenticated caller.",
            |pool: sqlx::PgPool, p, input: SkillChannelOptionsInput| async move {
                skill_channel_options(&pool, &p, input).await
            },
        );
        s.custom(
            "remote_options",
            Risk::ReadOnly,
            OnItem::No,
            "List remote skill channels from enabled skill centers (picker for cluster_add); any authenticated caller.",
            |pool: sqlx::PgPool, p, input: RemoteSkillOptionsInput| async move {
                remote_skill_options(&pool, &p, input).await
            },
        );
    }

    {
        let mut b = reg.resource("bundles", "bundle", "Skill bundles");
        b.list(
            "List the bundle catalog: local bundles plus remote bundles from enabled skill centers (admin only).",
            |pool: sqlx::PgPool, p, input: BundleListInput| async move {
                bundle_list(&pool, &p, input).await
            },
        )
        .admin_only();
        b.get(
            "Get a local bundle (slug, name, description, hidden flag, created_at); admin only.",
            |pool: sqlx::PgPool, p, input: BundleGetInput| async move {
                bundle_get(&pool, &p, input).await
            },
        )
        .admin_only();
        b.create(
            "Create a bundle with slug, name and description, then push a federation sync (admin only).",
            |pool: sqlx::PgPool, p, input: BundleCreateInput| async move {
                bundle_create(&pool, &p, input).await
            },
        )
        .admin_only();
        b.update(
            "Update a bundle's name, description and public-catalog visibility, then push federation + bundle syncs (admin only).",
            |pool: sqlx::PgPool, p, input: BundleUpdateInput| async move {
                bundle_update(&pool, &p, input).await
            },
        )
        .admin_only();
        b.delete(
            "Delete a bundle and its items, pushing federation + bundle syncs (admin only).",
            |pool: sqlx::PgPool, p, input: BundleDeleteInput| async move {
                bundle_delete(&pool, &p, input).await
            },
        )
        .admin_only();
        b.custom(
            "items",
            Risk::ReadOnly,
            OnItem::Yes,
            "List a bundle's items (skill slug + channel per item); admin only.",
            |pool: sqlx::PgPool, p, input: BundleItemsInput| async move {
                bundle_items(&pool, &p, input).await
            },
        )
        .admin_only();
        b.custom(
            "available_channels",
            Risk::ReadOnly,
            OnItem::No,
            "List all local skill channels (picker for item_add); admin only.",
            |pool: sqlx::PgPool, p, input: AvailableChannelsInput| async move {
                bundle_available_channels(&pool, &p, input).await
            },
        )
        .admin_only();
        b.custom(
            "item_add",
            Risk::Mutating,
            OnItem::Yes,
            "Add a skill channel to a bundle and push federation + bundle syncs; admin only.",
            |pool: sqlx::PgPool, p, input: BundleItemAddInput| async move {
                bundle_item_add(&pool, &p, input).await
            },
        )
        .admin_only();
        b.custom(
            "item_remove",
            Risk::Mutating,
            OnItem::No,
            "Remove a bundle item (by its bundle_items row id) and push federation + bundle syncs; admin only.",
            |pool: sqlx::PgPool, p, input: BundleItemRemoveInput| async move {
                bundle_item_remove(&pool, &p, input).await
            },
        )
        .admin_only();
        b.custom(
            "cluster_list",
            Risk::ReadOnly,
            OnItem::No,
            "List a cluster's assigned bundles (local and remote, with skill-center source); requires cluster read.",
            |pool: sqlx::PgPool, p, input: ClusterBundlesListInput| async move {
                cluster_bundle_list(&pool, &p, input).await
            },
        );
        b.custom(
            "cluster_add",
            Risk::Mutating,
            OnItem::No,
            "Assign a bundle to a cluster — local (bundle_id, rejecting skill-channel overlaps with already-assigned bundles) or remote (skill_center_id + remote_id + slug) — and push a skill sync; requires cluster write.",
            |pool: sqlx::PgPool, p, input: ClusterBundleAddInput| async move {
                cluster_bundle_add(&pool, &p, input).await
            },
        );
        b.custom(
            "cluster_remove",
            Risk::Mutating,
            OnItem::No,
            "Remove a bundle assignment from its cluster (by cluster_bundles row id) and push a skill sync; requires write access to the owning cluster.",
            |pool: sqlx::PgPool, p, input: ClusterBundleRemoveInput| async move {
                cluster_bundle_remove(&pool, &p, input).await
            },
        );
        b.custom(
            "options",
            Risk::ReadOnly,
            OnItem::No,
            "List local bundles (picker for cluster_add), excluding hide_from_public_catalog entries; any authenticated caller.",
            |pool: sqlx::PgPool, p, input: BundleOptionsInput| async move {
                bundle_options(&pool, &p, input).await
            },
        );
        b.custom(
            "remote_options",
            Risk::ReadOnly,
            OnItem::No,
            "List remote bundles from enabled skill centers (picker for cluster_add); any authenticated caller.",
            |pool: sqlx::PgPool, p, input: RemoteBundleOptionsInput| async move {
                remote_bundle_options(&pool, &p, input).await
            },
        );
    }
    }
    {
        use endpoints::mcp_servers::*;

    {
        let mut m = reg.resource("mcp_servers", "mcp_server", "MCP servers");
        m.list(
            "List the MCP server catalog: local servers plus remote servers from enabled skill centers (remote ones carry skill_center_name); admin only.",
            |pool: sqlx::PgPool, p, input: McpServersListInput| async move {
                mcp_server_list(&pool, &p, input).await
            },
        )
        .admin_only();
        m.get(
            "Get a local MCP server (slug, name, description, launch config, nix packages); admin only.",
            |pool: sqlx::PgPool, p, input: McpServerGetInput| async move {
                mcp_server_get(&pool, &p, input).await
            },
        )
        .admin_only();
        m.custom(
            "upsert",
            Risk::Mutating,
            OnItem::No,
            "Create (id omitted) or update (id set) an MCP server; config_json is a JSON string validated against the MCP server config schema. Pushes a federation sync. Admin only.",
            |pool: sqlx::PgPool, p, input: McpServerUpsertInput| async move {
                mcp_server_upsert(&pool, &p, input).await
            },
        )
        .admin_only();
        m.delete(
            "Delete an MCP server from the catalog and push federation + per-cluster MCP syncs; admin only.",
            |pool: sqlx::PgPool, p, input: McpServerDeleteInput| async move {
                mcp_server_delete(&pool, &p, input).await
            },
        )
        .admin_only();
        m.custom(
            "nix_package_add",
            Risk::Mutating,
            OnItem::Yes,
            "Add a nix package to the MCP server's dependency list (idempotent) and push a federation sync; admin only.",
            |pool: sqlx::PgPool, p, input: NixPackageAddInput| async move {
                mcp_server_nix_package_add(&pool, &p, input).await
            },
        )
        .admin_only();
        m.custom(
            "nix_package_remove",
            Risk::Mutating,
            OnItem::Yes,
            "Remove a nix package from the MCP server's dependency list and push a federation sync; admin only.",
            |pool: sqlx::PgPool, p, input: NixPackageRemoveInput| async move {
                mcp_server_nix_package_remove(&pool, &p, input).await
            },
        )
        .admin_only();
        m.custom(
            "dependent_skills",
            Risk::ReadOnly,
            OnItem::No,
            "List skill channels that declare a dependency on the MCP server; admin only.",
            |pool: sqlx::PgPool, p, input: DependentSkillsInput| async move {
                mcp_server_dependent_skills(&pool, &p, input).await
            },
        )
        .admin_only();
        m.custom(
            "options",
            Risk::ReadOnly,
            OnItem::No,
            "List local MCP servers as id/slug/name options (for bundle item selection); admin only.",
            |pool: sqlx::PgPool, p, input: McpServerOptionsInput| async move {
                mcp_server_options(&pool, &p, input).await
            },
        )
        .admin_only();
        m.custom(
            "options_all",
            Risk::ReadOnly,
            OnItem::No,
            "List local MCP servers as id/slug/name options (for cluster assignment), excluding hide_from_public_catalog entries; any authenticated caller.",
            |pool: sqlx::PgPool, p, input: McpServerOptionsAllInput| async move {
                mcp_server_options_all(&pool, &p, input).await
            },
        );
        m.custom(
            "remote_options",
            Risk::ReadOnly,
            OnItem::No,
            "List non-hidden MCP servers from enabled skill centers' cached catalogs; any authenticated caller.",
            |pool: sqlx::PgPool, p, input: RemoteMcpServerOptionsInput| async move {
                mcp_server_remote_options(&pool, &p, input).await
            },
        );
        m.custom(
            "cluster_list",
            Risk::ReadOnly,
            OnItem::No,
            "List a cluster's direct MCP server assignments (local and remote); requires cluster read.",
            |pool: sqlx::PgPool, p, input: ClusterMcpServersInput| async move {
                mcp_server_cluster_list(&pool, &p, input).await
            },
        );
        m.custom(
            "cluster_from_bundles",
            Risk::ReadOnly,
            OnItem::No,
            "List MCP servers a cluster gets via its assigned bundles, flagging ones shadowed by a direct assignment; requires cluster read.",
            |pool: sqlx::PgPool, p, input: ClusterMcpServersInput| async move {
                mcp_server_cluster_from_bundles(&pool, &p, input).await
            },
        );
        m.custom(
            "cluster_transitive",
            Risk::ReadOnly,
            OnItem::No,
            "List MCP servers a cluster gets transitively via skill dependencies (direct skill assignments win over bundles), flagging ones shadowed by a direct or bundle assignment; requires cluster read.",
            |pool: sqlx::PgPool, p, input: ClusterMcpServersInput| async move {
                mcp_server_cluster_transitive(&pool, &p, input).await
            },
        );
        m.custom(
            "cluster_attach",
            Risk::Mutating,
            OnItem::No,
            "Attach an MCP server to a cluster: local (mcp_server_id) or remote (skill_center_id + remote_id + slug). Pushes a per-cluster MCP sync. Requires cluster write.",
            |pool: sqlx::PgPool, p, input: ClusterMcpServerAttachInput| async move {
                mcp_server_cluster_attach(&pool, &p, input).await
            },
        );
        m.custom(
            "cluster_detach",
            Risk::Mutating,
            OnItem::No,
            "Detach an MCP server assignment from its cluster (by assignment row id) and push a per-cluster MCP sync; requires write access to the owning cluster.",
            |pool: sqlx::PgPool, p, input: ClusterMcpServerDetachInput| async move {
                mcp_server_cluster_detach(&pool, &p, input).await
            },
        );
    }

    {
        let mut b = reg.resource("mcp_bundles", "mcp_bundle", "MCP bundles");
        b.list(
            "List the MCP bundle catalog: local bundles plus remote bundles from enabled skill centers (remote ones carry skill_center_name); admin only.",
            |pool: sqlx::PgPool, p, input: McpBundlesListInput| async move {
                mcp_bundle_list(&pool, &p, input).await
            },
        )
        .admin_only();
        b.get(
            "Get a local MCP bundle (slug, name, description); admin only.",
            |pool: sqlx::PgPool, p, input: McpBundleGetInput| async move {
                mcp_bundle_get(&pool, &p, input).await
            },
        )
        .admin_only();
        b.create(
            "Create an MCP bundle with slug, name and description, and push a federation sync; admin only.",
            |pool: sqlx::PgPool, p, input: McpBundleCreateInput| async move {
                mcp_bundle_create(&pool, &p, input).await
            },
        )
        .admin_only();
        b.update(
            "Update an MCP bundle's name, description and catalog visibility, and push federation + per-cluster MCP syncs; admin only.",
            |pool: sqlx::PgPool, p, input: McpBundleUpdateInput| async move {
                mcp_bundle_update(&pool, &p, input).await
            },
        )
        .admin_only();
        b.delete(
            "Delete an MCP bundle and push federation + per-cluster MCP syncs; admin only.",
            |pool: sqlx::PgPool, p, input: McpBundleDeleteInput| async move {
                mcp_bundle_delete(&pool, &p, input).await
            },
        )
        .admin_only();
        b.custom(
            "items",
            Risk::ReadOnly,
            OnItem::No,
            "List the MCP servers contained in a bundle; admin only.",
            |pool: sqlx::PgPool, p, input: McpBundleItemsInput| async move {
                mcp_bundle_items(&pool, &p, input).await
            },
        )
        .admin_only();
        b.custom(
            "item_add",
            Risk::Mutating,
            OnItem::No,
            "Add an MCP server to a bundle and push federation + per-cluster MCP syncs; admin only.",
            |pool: sqlx::PgPool, p, input: McpBundleItemAddInput| async move {
                mcp_bundle_item_add(&pool, &p, input).await
            },
        )
        .admin_only();
        b.custom(
            "item_remove",
            Risk::Mutating,
            OnItem::No,
            "Remove an MCP server from a bundle (by bundle item row id) and push federation + per-cluster MCP syncs; admin only.",
            |pool: sqlx::PgPool, p, input: McpBundleItemRemoveInput| async move {
                mcp_bundle_item_remove(&pool, &p, input).await
            },
        )
        .admin_only();
        b.custom(
            "options_all",
            Risk::ReadOnly,
            OnItem::No,
            "List local MCP bundles as id/slug/name options (for cluster assignment), excluding hide_from_public_catalog entries; any authenticated caller.",
            |pool: sqlx::PgPool, p, input: McpBundleOptionsAllInput| async move {
                mcp_bundle_options_all(&pool, &p, input).await
            },
        );
        b.custom(
            "remote_options",
            Risk::ReadOnly,
            OnItem::No,
            "List non-hidden MCP bundles from enabled skill centers' cached catalogs; any authenticated caller.",
            |pool: sqlx::PgPool, p, input: RemoteMcpBundleOptionsInput| async move {
                mcp_bundle_remote_options(&pool, &p, input).await
            },
        );
        b.custom(
            "cluster_list",
            Risk::ReadOnly,
            OnItem::No,
            "List a cluster's MCP bundle assignments (local and remote); requires cluster read.",
            |pool: sqlx::PgPool, p, input: ClusterMcpBundlesInput| async move {
                mcp_bundle_cluster_list(&pool, &p, input).await
            },
        );
        b.custom(
            "cluster_attach",
            Risk::Mutating,
            OnItem::No,
            "Attach an MCP bundle to a cluster: local (bundle_id, rejected if it overlaps an already-assigned bundle) or remote (skill_center_id + remote_id + slug). Pushes a per-cluster MCP sync. Requires cluster write.",
            |pool: sqlx::PgPool, p, input: ClusterMcpBundleAttachInput| async move {
                mcp_bundle_cluster_attach(&pool, &p, input).await
            },
        );
        b.custom(
            "cluster_detach",
            Risk::Mutating,
            OnItem::No,
            "Detach an MCP bundle assignment from its cluster (by assignment row id) and push a per-cluster MCP sync; requires write access to the owning cluster.",
            |pool: sqlx::PgPool, p, input: ClusterMcpBundleDetachInput| async move {
                mcp_bundle_cluster_detach(&pool, &p, input).await
            },
        );
    }
    }
    {
        use endpoints::rollouts::*;

    {
        let mut r = reg.resource("rollouts", "rollout", "Rollouts");
        r.list(
            "List all rollouts with stage counts and, for rolling rollouts, a health rollup from the latest per-stage gate evaluations (admin only).",
            |pool: sqlx::PgPool, p, input: RolloutListInput| async move {
                rollout_list(&pool, &p, input).await
            },
        )
        .admin_only();
        r.get(
            "Get full rollout detail: target/baseline versions, ordered stages with per-stage heartbeat progress and latest gate evaluation, health rollup, and delivered clusters (admin only).",
            |pool: sqlx::PgPool, p, input: RolloutGetInput| async move {
                rollout_get(&pool, &p, input).await
            },
        )
        .admin_only();
        r.create(
            "Create a staged rollout of a daemon version and/or nixpkgs commit. stage_ids is an ordered list of rollout-group UUIDs (or the \"__all__\" sentinel for all clusters); rejects version/nixpkgs downgrades. Returns the new rollout id (admin only).",
            |pool: sqlx::PgPool, p, input: RolloutCreateInput| async move {
                rollout_create(&pool, &p, input).await
            },
        )
        .admin_only();
        r.delete(
            "Delete a rollout and its stages (admin only).",
            |pool: sqlx::PgPool, p, input: RolloutDeleteInput| async move {
                rollout_delete(&pool, &p, input).await
            },
        )
        .admin_only();
        r.custom(
            "action",
            Risk::Destructive,
            OnItem::Yes,
            "Apply a lifecycle action to a rollout (admin only). `action` values: \"start\" (capture baseline, begin stage 0), \"advance\" (complete the rolling stage and start the next; completes the rollout after the last), \"pause\", \"resume\", \"complete\" (mark all stages completed and pin the target on every cohort cluster), \"rollback\" (mark shipped stages rolled_back and rewind cluster pins to the start-time baseline — hard to reverse), \"delete\" (remove the rollout).",
            |pool: sqlx::PgPool, p, input: RolloutActionInput| async move {
                rollout_action_apply(&pool, &p, input).await
            },
        )
        .admin_only();
        r.custom(
            "available_versions",
            Risk::ReadOnly,
            OnItem::No,
            "List the daemon versions known to the server (picker for rollout create); admin only.",
            |pool: sqlx::PgPool, p, input: AvailableVersionsInput| async move {
                rollout_available_versions(&pool, &p, input).await
            },
        )
        .admin_only();
        r.custom(
            "stage_gate_get",
            Risk::ReadOnly,
            OnItem::No,
            "Get a rollout stage's health-gate config, or null when the stage has no gate; admin only.",
            |pool: sqlx::PgPool, p, input: StageGateGetInput| async move {
                rollout_stage_gate_get(&pool, &p, input).await
            },
        )
        .admin_only();
        r.custom(
            "stage_gate_update",
            Risk::Mutating,
            OnItem::No,
            "Set or remove a rollout stage's health gate (omit gate or set enabled=false to remove); apply_to_all writes the same gate to every stage of the rollout. Admin only.",
            |pool: sqlx::PgPool, p, input: StageGateUpdateInput| async move {
                rollout_stage_gate_update(&pool, &p, input).await
            },
        )
        .admin_only();
        r.custom(
            "stage_reevaluate",
            Risk::Mutating,
            OnItem::No,
            "Re-run the health-gate evaluation for every rolling stage of the stage's rollout and store the results; admin only.",
            |pool: sqlx::PgPool, p, input: StageReevaluateInput| async move {
                rollout_stage_reevaluate(&pool, &p, input).await
            },
        )
        .admin_only();
        r.custom(
            "stage_request_assessment",
            Risk::Mutating,
            OnItem::No,
            "Push a request-assessment message to every connected daemon in the stage's cohort; returns cohort size and how many daemons received it. Admin only.",
            |pool: sqlx::PgPool, p, input: StagePushInput| async move {
                rollout_stage_request_assessment(&pool, &p, input).await
            },
        )
        .admin_only();
        r.custom(
            "stage_self_update",
            Risk::Mutating,
            OnItem::No,
            "Push a self-update trigger to every connected daemon in the stage's cohort; returns cohort size and how many daemons received it. Admin only.",
            |pool: sqlx::PgPool, p, input: StagePushInput| async move {
                rollout_stage_self_update(&pool, &p, input).await
            },
        )
        .admin_only();
        r.custom(
            "stage_sync_nixpkgs",
            Risk::Mutating,
            OnItem::No,
            "Push a nixpkgs-sync trigger to every connected daemon in the stage's cohort; returns cohort size and how many daemons received it. Admin only.",
            |pool: sqlx::PgPool, p, input: StagePushInput| async move {
                rollout_stage_sync_nixpkgs(&pool, &p, input).await
            },
        )
        .admin_only();
    }

    {
        let mut g = reg.resource("rollout_groups", "rollout_group", "Rollout groups");
        g.list(
            "List rollout groups with member counts (excludes the implicit all-clusters group); admin only.",
            |pool: sqlx::PgPool, p, input: GroupListInput| async move {
                group_list(&pool, &p, input).await
            },
        )
        .admin_only();
        g.get(
            "Get a rollout group with its member clusters; admin only.",
            |pool: sqlx::PgPool, p, input: GroupGetInput| async move {
                group_get(&pool, &p, input).await
            },
        )
        .admin_only();
        g.create(
            "Create a rollout group with a name and description (admin only).",
            |pool: sqlx::PgPool, p, input: GroupCreateInput| async move {
                group_create(&pool, &p, input).await
            },
        )
        .admin_only();
        g.delete(
            "Delete a rollout group and its memberships (the implicit All Clusters group cannot be deleted); admin only.",
            |pool: sqlx::PgPool, p, input: GroupDeleteInput| async move {
                group_delete(&pool, &p, input).await
            },
        )
        .admin_only();
        g.custom(
            "options",
            Risk::ReadOnly,
            OnItem::No,
            "List rollout groups as id+name picker options (excludes the implicit all-clusters group); admin only.",
            |pool: sqlx::PgPool, p, input: GroupOptionsInput| async move {
                group_options(&pool, &p, input).await
            },
        )
        .admin_only();
        g.custom(
            "available_clusters",
            Risk::ReadOnly,
            OnItem::No,
            "List clusters not yet in the rollout group (picker for member_add); admin only.",
            |pool: sqlx::PgPool, p, input: GroupAvailableClustersInput| async move {
                group_available_clusters(&pool, &p, input).await
            },
        )
        .admin_only();
        g.custom(
            "member_add",
            Risk::Mutating,
            OnItem::No,
            "Add a cluster to a rollout group; admin only.",
            |pool: sqlx::PgPool, p, input: MemberAddInput| async move {
                group_member_add(&pool, &p, input).await
            },
        )
        .admin_only();
        g.custom(
            "member_add_all",
            Risk::Mutating,
            OnItem::No,
            "Add every cluster not yet in the rollout group; returns the number of clusters added. Admin only.",
            |pool: sqlx::PgPool, p, input: MemberAddAllInput| async move {
                group_member_add_all(&pool, &p, input).await
            },
        )
        .admin_only();
        g.custom(
            "member_remove",
            Risk::Mutating,
            OnItem::No,
            "Remove a member (by its rollout_group_members row id) from its rollout group; admin only.",
            |pool: sqlx::PgPool, p, input: MemberRemoveInput| async move {
                group_member_remove(&pool, &p, input).await
            },
        )
        .admin_only();
        g.custom(
            "set_description",
            Risk::Mutating,
            OnItem::No,
            "Update a rollout group's description; admin only.",
            |pool: sqlx::PgPool, p, input: GroupSetDescriptionInput| async move {
                group_set_description(&pool, &p, input).await
            },
        )
        .admin_only();
    }
    }
    {
        use endpoints::skill_centers::*;

    let mut s = reg.resource("skill_centers", "skill_center", "Skill centers");
    s.list(
        "List configured skill centers, highest priority first (admin only).",
        |pool: sqlx::PgPool, p, input: SkillCentersListInput| async move {
            skill_center_list(&pool, &p, input).await
        },
    )
    .admin_only();
    s.get(
        "Get a skill center by id (admin only). The federation token is never returned.",
        |pool: sqlx::PgPool, p, input: SkillCenterGetInput| async move {
            skill_center_get(&pool, &p, input).await
        },
    )
    .admin_only();
    s.create(
        "Add a skill center (name, url, federation token, priority, enabled); returns its id (admin only).",
        |pool: sqlx::PgPool, p, input: SkillCenterCreateInput| async move {
            skill_center_create(&pool, &p, input).await
        },
    )
    .admin_only();
    s.update(
        "Update a skill center; an empty federation_token keeps the stored one. The built-in center cannot be edited (admin only).",
        |pool: sqlx::PgPool, p, input: SkillCenterUpdateInput| async move {
            skill_center_update(&pool, &p, input).await
        },
    )
    .admin_only();
    s.delete(
        "Delete a skill center; the built-in center cannot be deleted (admin only).",
        |pool: sqlx::PgPool, p, input: SkillCenterDeleteInput| async move {
            skill_center_delete(&pool, &p, input).await
        },
    )
    .admin_only();
    s.custom(
        "catalog_summary",
        Risk::ReadOnly,
        OnItem::Yes,
        "Summarize the skill center's cached catalog (channel/bundle/MCP counts and last fetch time); zeros if never synced (admin only).",
        |pool: sqlx::PgPool, p, input: CatalogSummaryInput| async move {
            skill_center_catalog_summary(&pool, &p, input).await
        },
    )
    .admin_only();
    s.custom(
        "sync_now",
        Risk::Mutating,
        OnItem::Yes,
        "Fetch the skill center's catalog from its remote URL now, update the cache, and return the fresh summary (admin only).",
        |pool: sqlx::PgPool, p, input: SkillCenterSyncInput| async move {
            skill_center_sync_now(&pool, &p, input).await
        },
    )
    .admin_only();
    }
    {
        use endpoints::imports::*;

    let mut s = reg.resource("import_sources", "import_source", "Import sources");
    s.list(
        "List skill import sources, newest first (admin only).",
        |pool: sqlx::PgPool, p, input: ImportSourcesListInput| async move {
            import_source_list(&pool, &p, input).await
        },
    )
    .admin_only();
    s.get(
        "Get an import source by id (admin only).",
        |pool: sqlx::PgPool, p, input: ImportSourceGetInput| async move {
            import_source_get(&pool, &p, input).await
        },
    )
    .admin_only();
    s.create(
        "Add an import source (git repo or ClawHub package); returns its id (admin only).",
        |pool: sqlx::PgPool, p, input: ImportSourceCreateInput| async move {
            import_source_create(&pool, &p, input).await
        },
    )
    .admin_only();
    s.update(
        "Update an import source's name, config, channel and auto-sync flag (admin only).",
        |pool: sqlx::PgPool, p, input: ImportSourceUpdateInput| async move {
            import_source_update(&pool, &p, input).await
        },
    )
    .admin_only();
    s.delete(
        "Delete an import source; with remove_skills=true also delete the skills it imported (admin only).",
        |pool: sqlx::PgPool, p, input: ImportSourceDeleteInput| async move {
            import_source_delete(&pool, &p, input).await
        },
    )
    .admin_only();
    s.custom(
        "trigger_sync",
        Risk::Mutating,
        OnItem::Yes,
        "Start a background import sync for the source; creates an import job and returns immediately (admin only).",
        |pool: sqlx::PgPool, p, input: TriggerSyncInput| async move {
            import_source_trigger_sync(&pool, &p, input).await
        },
    )
    .admin_only();
    s.custom(
        "jobs",
        Risk::ReadOnly,
        OnItem::Yes,
        "List the source's 20 most recent import jobs with status and log (admin only).",
        |pool: sqlx::PgPool, p, input: ImportJobsListInput| async move {
            import_source_jobs(&pool, &p, input).await
        },
    )
    .admin_only();
    s.custom(
        "search_clawhub",
        Risk::ReadOnly,
        OnItem::No,
        "Search the configured ClawHub registry for importable skill packages (admin only).",
        |pool: sqlx::PgPool, p, input: ClawHubSearchInput| async move {
            import_source_search_clawhub(&pool, &p, input).await
        },
    )
    .admin_only();
    }
    {
        use endpoints::fleet::*;
    let mut f = reg.resource("fleet", "fleet", "Fleet");
    f.custom(
        "status",
        Risk::ReadOnly,
        OnItem::No,
        "Live fleet status: every daemon heartbeat visible to the caller (cluster, hostname, version, services, tunnels, sample), optionally filtered to a rollout stage's cohort.",
        |pool: sqlx::PgPool, p, input: FleetStatusInput| async move {
            fleet_status(&pool, &p, input).await
        },
    );
    f.custom(
        "detail",
        Risk::ReadOnly,
        OnItem::No,
        "Per-instance detail: latest heartbeat, inventory, security posture, dynamic sample and per-service probe results; requires read access to the instance's cluster.",
        |pool: sqlx::PgPool, p, input: FleetDetailInput| async move {
            fleet_detail(&pool, &p, input).await
        },
    );
    f.custom(
        "overview",
        Risk::ReadOnly,
        OnItem::No,
        "Command-center snapshot: online/total instances, service health, rollout counts, open staff pings, failure signals and a recent-activity feed, scoped to the caller's accessible clusters.",
        |pool: sqlx::PgPool, p, input: OverviewInput| async move {
            fleet_overview(&pool, &p, input).await
        },
    );
    f.custom(
        "delete_stale_instance",
        Risk::Destructive,
        OnItem::No,
        "Delete a stale daemon heartbeat (only if it last reported more than 24h ago); cascades to its assessments and probes. Requires write access to the owning cluster.",
        |pool: sqlx::PgPool, p, input: DeleteStaleInstanceInput| async move {
            fleet_delete_stale_instance(&pool, &p, input).await
        },
    );
    }
    {
        use endpoints::healer::*;
    let mut h = reg.resource("healer", "healer", "Healer");
    h.custom(
        "pings_list",
        Risk::ReadOnly,
        OnItem::No,
        "List healer staff pings across clusters visible to the caller (unresolved first, newest first, max 200).",
        |pool: sqlx::PgPool, p, input: StaffPingsListInput| async move {
            healer_pings_list(&pool, &p, input).await
        },
    );
    h.custom(
        "ping_resolve",
        Risk::Mutating,
        OnItem::No,
        "Mark a healer staff ping as resolved by the caller.",
        |pool: sqlx::PgPool, p, input: PingResolveInput| async move {
            healer_ping_resolve(&pool, &p, input).await
        },
    );
    }
    {
        use endpoints::ai::*;
    let mut a = reg.resource("ai", "ai", "AI");
    a.custom(
        "generate_name_desc",
        Risk::Mutating,
        OnItem::No,
        "Generate a concise name + description for a skill, bundle, MCP server, or MCP bundle via the Anthropic API (external call that costs money; nothing is persisted).",
        |pool: sqlx::PgPool, p, input: GenerateNameDescInput| async move {
            ai_generate_name_desc(&pool, &p, input).await
        },
    );
    a.custom(
        "spend",
        Risk::ReadOnly,
        OnItem::No,
        "Admin-only: aggregate AI token usage (healer + chat) over the last 30 days into a per-model breakdown (tokens in/out, sessions, daily trend, estimated USD for priced models).",
        |pool: sqlx::PgPool, p, input: AiSpendInput| async move {
            ai_spend(&pool, &p, input).await
        },
    )
    .admin_only();
    a.custom(
        "save_generated_name_desc",
        Risk::Mutating,
        OnItem::No,
        "Save a generated name + description onto the given entity (skill, bundle, MCP server, or MCP bundle); bundle updates are pushed to connected daemons.",
        |pool: sqlx::PgPool, p, input: SaveGeneratedNameDescInput| async move {
            ai_save_generated_name_desc(&pool, &p, input).await
        },
    );
    }

    endpoints::docs::register(&mut reg);

    reg
}

#[cfg(all(test, feature = "server"))]
mod tests {
    /// The generated OpenAPI document must parse into utoipa's typed model —
    /// `http_router` panics otherwise, so catch it at test time.
    #[tokio::test]
    async fn openapi_document_parses_into_utoipa() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://localhost/unused")
            .expect("lazy pool");
        let reg = super::build_registry(pool);
        let doc = reg.openapi_json();
        let parsed: Result<utoipa::openapi::OpenApi, _> = serde_json::from_value(doc);
        assert!(parsed.is_ok(), "openapi must parse: {:?}", parsed.err());
    }

    /// Mounting the axum router panics on route collisions (e.g. a resource
    /// path clashing with the /api/v1/docs Swagger mount) — build it in tests
    /// so a bad registration fails here instead of crashing server startup.
    #[tokio::test]
    async fn http_router_mounts_without_route_collisions() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://localhost/unused")
            .expect("lazy pool");
        let reg = super::build_registry(pool.clone());
        let _router = reg.http_router(pool);
    }

    /// Global-admin tools aren't shown to an org admin; their org's tools are.
    #[tokio::test]
    async fn admin_only_tools_are_hidden_from_non_admins() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://localhost/unused")
            .expect("lazy pool");
        let reg = super::build_registry(pool);
        let tool = |name: &str| reg.endpoints().iter().find(|e| e.tool_name() == name).unwrap().clone();
        let org = uuid::Uuid::from_u128(1);
        let mut org_admin = plan_ai_api_mcp::Principal::scoped("ada@acme.io", [org].into(), [org].into());
        org_admin.scopes = serde_json::json!({ "org_admin": [org] });
        let admin = plan_ai_api_mcp::Principal::admin("token:admin");
        for name in ["cluster_create", "user_set_admin", "rollout_create", "token_federation_create"] {
            assert!(!tool(name).visible_to(&org_admin), "{name} shown to a non-admin");
            assert!(tool(name).visible_to(&admin), "{name} hidden from an admin");
        }
        for name in ["cluster_list", "cluster_get"] {
            assert!(tool(name).visible_to(&org_admin), "{name} hidden from an org admin");
        }
    }
}
