//! API-MCP endpoint modules, one per domain. Each module holds the DTOs
//! (Input/Output structs with `schemars::JsonSchema`), the domain-logic
//! handlers (`#[api_mcp_dioxus_server]`-annotated), and thereby the generated
//! Dioxus `#[server]` wrappers the UI calls.

pub mod ai;
pub mod certificates;
pub mod clusters;
pub mod daemon_versions;
pub mod docs;
pub mod fleet;
pub mod healer;
pub mod imports;
pub mod mcp_servers;
pub mod organizations;
pub mod rollouts;
pub mod skill_centers;
pub mod skills;
pub mod tokens;
pub mod users;

/// Map an internal error to a framework 500.
#[cfg(feature = "server")]
pub(crate) fn internal<E: std::fmt::Display>(e: E) -> plan_ai_api_mcp::ApiError {
    plan_ai_api_mcp::ApiError::internal(e.to_string())
}

/// Map a failed xzar sync to a framework error.
///
/// An unconfigured xzar is an expected deployment state (no binary cache
/// wired up), not a server fault; `fetch_pins` also reports an unreachable
/// cache the same way. Both are 400s the caller can act on, so they must not
/// surface through the generic 500 path.
#[cfg(feature = "server")]
pub(crate) fn xzar_sync_error(e: String) -> plan_ai_api_mcp::ApiError {
    let actionable = e == "xzar not configured" || e.starts_with("xzar request failed");
    if actionable {
        plan_ai_api_mcp::ApiError::bad_request(e)
    } else {
        internal(e)
    }
}

#[cfg(all(test, feature = "server"))]
mod tests {
    use super::*;

    fn status(e: &str) -> u16 {
        xzar_sync_error(e.to_string()).status().as_u16()
    }

    #[test]
    fn xzar_unavailable_is_a_client_error() {
        // An unconfigured / unreachable xzar is an expected deployment state.
        assert_eq!(status("xzar not configured"), 400);
        assert_eq!(status("xzar request failed: connection refused"), 400);
        // Anything else (e.g. a malformed cache response) stays a 500.
        assert_eq!(status("failed to parse xzar response: bad json"), 500);
    }

    /// Tables whose rows an operator can keep out of the public catalog.
    const CATALOG_TABLES: [&str; 4] = ["skills", "bundles", "mcp_servers", "mcp_server_bundles"];

    /// Every `(file, source)` under `src/api_mcp/endpoints`.
    fn endpoint_sources() -> Vec<(std::path::PathBuf, String)> {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/api_mcp/endpoints");
        let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
            .expect("read endpoints dir")
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|e| e == "rs"))
            .collect();
        files.sort();
        files
            .into_iter()
            .map(|p| {
                let src = std::fs::read_to_string(&p).expect("read endpoint source");
                (p, src)
            })
            .collect()
    }

    /// `(name, body)` for each `pub async fn` handler in a module.
    fn handlers(src: &str) -> Vec<(&str, &str)> {
        const MARKER: &str = "pub async fn ";
        let starts: Vec<(usize, &str)> = src
            .match_indices(MARKER)
            .map(|(at, _)| {
                let rest = &src[at + MARKER.len()..];
                let len = rest
                    .find(|c: char| !(c.is_alphanumeric() || c == '_'))
                    .unwrap_or(rest.len());
                (at, &rest[..len])
            })
            .collect();
        starts
            .iter()
            .enumerate()
            .map(|(i, (at, name))| {
                let end = starts.get(i + 1).map_or(src.len(), |(next, _)| *next);
                (*name, &src[*at..end])
            })
            .collect()
    }

    /// Whether `body` scans (FROM/JOIN) the given table.
    fn scans_table(body: &str, table: &str) -> bool {
        ["FROM ", "JOIN "].iter().any(|keyword| {
            let needle = format!("{keyword}{table}");
            body.match_indices(&needle).any(|(at, _)| {
                !body[at + needle.len()..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_')
            })
        })
    }

    /// Regression guard for the 2026-11-01 unguarded-catalog-listing finding: a
    /// handler that reads a `hide_from_public_catalog` table must either exclude
    /// the hidden rows (the filter every other surface applies) or check
    /// permission first. Otherwise any authenticated bearer sees rows the
    /// operator deliberately kept out of the public catalog.
    #[test]
    fn catalog_reads_filter_hidden_rows_or_check_permission() {
        let mut violations = Vec::new();
        for (path, src) in endpoint_sources() {
            for (name, body) in handlers(&src) {
                let reads_catalog = CATALOG_TABLES.iter().any(|t| scans_table(body, t));
                let filtered = body.contains("hide_from_public_catalog");
                let checked = body.contains("require_");
                if reads_catalog && !filtered && !checked {
                    violations.push(format!("{}: {}", path.display(), name));
                }
            }
        }
        assert!(
            violations.is_empty(),
            "handlers read a hide_from_public_catalog table without filtering it \
             or checking permission:\n{}",
            violations.join("\n")
        );
    }
}
