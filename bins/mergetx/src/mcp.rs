use mergetx_core::ConflictSlice;
use mergetx_tx::{Engine, Transaction};
use rmcp::{
    Json, ServerHandler, ServiceExt,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{ServerCapabilities, ServerInfo},
    schemars::{self, JsonSchema},
    tool, tool_handler, tool_router,
    transport::io::stdio,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, path::PathBuf};

type ToolObject = BTreeMap<String, Value>;

#[derive(Clone)]
struct TxMcpServer {
    repo: PathBuf,
    tool_router: ToolRouter<Self>,
}

impl TxMcpServer {
    fn new(repo: PathBuf) -> Self {
        Self {
            repo,
            tool_router: Self::tool_router(),
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BeginArgs {
    target_ref: String,
    #[serde(default)]
    base_oid: Option<String>,
    request_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LeaseArgs {
    tx_id: String,
    symbols: Vec<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PrepareArgs {
    tx_id: String,
    head_oid: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CommitArgs {
    tx_id: String,
    commit_token: String,
    request_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SliceArgs {
    tx_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AbortArgs {
    tx_id: String,
    request_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct StatusArgs {
    tx_id: String,
}

async fn with_engine<T, F>(repo: PathBuf, operation: F) -> Result<Json<ToolObject>, String>
where
    T: Serialize + Send + 'static,
    F: FnOnce(&mut Engine) -> Result<T, String> + Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        let mut engine = Engine::open(&repo).map_err(|e| e.to_string())?;
        let result = operation(&mut engine)?;
        let value = serde_json::to_value(result).map_err(|e| e.to_string())?;
        let Value::Object(fields) = value else {
            return Err("MCP transaction result must be a JSON object".into());
        };
        Ok(Json(fields.into_iter().collect()))
    })
    .await
    .map_err(|e| format!("transaction worker failed: {e}"))?
}

fn transaction_json(transaction: Transaction) -> Transaction {
    transaction
}

#[tool_router]
impl TxMcpServer {
    #[tool(
        name = "tx_begin",
        description = "Create or replay a durable merge transaction for an unchecked-out integration ref."
    )]
    async fn tx_begin(
        &self,
        Parameters(args): Parameters<BeginArgs>,
    ) -> Result<Json<ToolObject>, String> {
        let repo = self.repo.clone();
        with_engine(repo, move |engine| {
            engine
                .begin(&args.target_ref, args.base_oid.as_deref(), &args.request_id)
                .map(transaction_json)
                .map_err(|e| e.to_string())
        })
        .await
    }

    #[tool(
        name = "tx_lease",
        description = "Register nonblocking advisory symbol leases and return overlapping active transactions."
    )]
    async fn tx_lease(
        &self,
        Parameters(args): Parameters<LeaseArgs>,
    ) -> Result<Json<ToolObject>, String> {
        let repo = self.repo.clone();
        with_engine(repo, move |engine| {
            engine
                .lease(&args.tx_id, &args.symbols)
                .map_err(|e| e.to_string())
        })
        .await
    }

    #[tool(
        name = "tx_prepare",
        description = "Merge a candidate commit onto the latest integration OID, run interface checks and Cargo validation, and return a commit token or conflict state."
    )]
    async fn tx_prepare(
        &self,
        Parameters(args): Parameters<PrepareArgs>,
    ) -> Result<Json<ToolObject>, String> {
        let repo = self.repo.clone();
        with_engine(repo, move |engine| {
            engine
                .prepare(&args.tx_id, &args.head_oid)
                .map(transaction_json)
                .map_err(|e| e.to_string())
        })
        .await
    }

    #[tool(
        name = "tx_commit",
        description = "Advance the integration ref with compare-and-swap using a validated transaction's commit token."
    )]
    async fn tx_commit(
        &self,
        Parameters(args): Parameters<CommitArgs>,
    ) -> Result<Json<ToolObject>, String> {
        let repo = self.repo.clone();
        with_engine(repo, move |engine| {
            engine
                .commit(&args.tx_id, &args.commit_token, &args.request_id)
                .map(transaction_json)
                .map_err(|e| e.to_string())
        })
        .await
    }

    #[tool(
        name = "tx_conflict_slice",
        description = "Return the version-bound conflict slice and repair scope, serialized within the transaction's 4096-byte budget."
    )]
    async fn tx_conflict_slice(
        &self,
        Parameters(args): Parameters<SliceArgs>,
    ) -> Result<Json<ToolObject>, String> {
        let repo = self.repo.clone();
        with_engine(repo, move |engine| {
            let serialized = engine.slice(&args.tx_id).map_err(|e| e.to_string())?;
            let slice: ConflictSlice =
                serde_json::from_str(&serialized).map_err(|e| e.to_string())?;
            Ok(slice)
        })
        .await
    }

    #[tool(
        name = "tx_abort",
        description = "Abort a transaction and release its advisory symbol leases."
    )]
    async fn tx_abort(
        &self,
        Parameters(args): Parameters<AbortArgs>,
    ) -> Result<Json<ToolObject>, String> {
        let repo = self.repo.clone();
        with_engine(repo, move |engine| {
            engine
                .abort(&args.tx_id, &args.request_id)
                .map(transaction_json)
                .map_err(|e| e.to_string())
        })
        .await
    }

    #[tool(
        name = "tx_status",
        description = "Read the durable transaction state, validation summary, current integration OID and retry counters."
    )]
    async fn tx_status(
        &self,
        Parameters(args): Parameters<StatusArgs>,
    ) -> Result<Json<ToolObject>, String> {
        let repo = self.repo.clone();
        with_engine(repo, move |engine| {
            engine.status(&args.tx_id).map_err(|e| e.to_string())
        })
        .await
    }
}

#[tool_handler]
impl ServerHandler for TxMcpServer {
    fn get_info(&self) -> ServerInfo {
        ServerInfo {
            instructions: Some(
                "mergetx provides durable Rust merge transactions. Cargo validation executes trusted repository build scripts and procedural macros.".into(),
            ),
            capabilities: ServerCapabilities::builder().enable_tools().build(),
            ..Default::default()
        }
    }
}

pub async fn serve(repo: PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    let _ = Engine::open(&repo)?;
    let service = TxMcpServer::new(repo).serve(stdio()).await?;
    service.waiting().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tool_schemas_are_strict_and_explicit() {
        let begin = schemars::schema_for!(BeginArgs);
        let schema = serde_json::to_value(begin).unwrap();
        assert_eq!(schema["required"], json!(["target_ref", "request_id"]));
        assert_eq!(schema["additionalProperties"], false);

        let tools = TxMcpServer::new(PathBuf::from(".")).tool_router.list_all();
        let mut names: Vec<_> = tools.iter().map(|tool| tool.name.as_ref()).collect();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "tx_abort",
                "tx_begin",
                "tx_commit",
                "tx_conflict_slice",
                "tx_lease",
                "tx_prepare",
                "tx_status"
            ]
        );
    }
}
