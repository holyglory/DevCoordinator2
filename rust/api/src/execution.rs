//! Execution inventory is separate from application listener registrations.
use devcoordinator2_worker::{Demand, Health};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Host {
    pub name: String,
    pub target: String,
    pub online: bool,
    pub paused: bool,
    pub last_seen: Option<u64>,
    pub health: Option<Health>,
    pub problem: Option<String>,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Inventory {
    pub hosts: Vec<Host>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Device {
    pub name: String,
    pub os: String,
    pub target: String,
    pub online: bool,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Devices {
    pub devices: Vec<Device>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = strict_action)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Configure {
    Add { name: String, target: String },
    Pause { name: String, paused: bool },
    Remove { name: String },
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Submit {
    pub host: String,
    pub repository_id: String,
    pub path: String,
    pub title: String,
    pub command: Vec<String>,
    #[serde(default)]
    pub outputs: Vec<String>,
    /// Relative regular files. Omit for all currently present tracked files.
    #[serde(default)]
    pub inputs: Vec<String>,
    #[serde(default)]
    pub demand: Demand,
    #[serde(default)]
    pub native: bool,
    #[serde(default)]
    pub reservation_seconds: u32,
    pub idempotency_key: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Reference {
    pub id: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Status {
    pub id: String,
    pub host: String,
    pub phase: String,
    pub problem: Option<String>,
    pub exit_code: Option<i32>,
    pub result_sha256: Option<String>,
    pub source_sha256: Option<String>,
    pub attempts: u32,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Read {
    pub id: String,
    #[serde(default)]
    pub offset: u64,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ResultChunk {
    pub sha256: String,
    pub total: u64,
    pub offset: u64,
    pub data: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = strict_action)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Broker {
    Sync {
        active: Vec<devcoordinator2_worker::QueueItem>,
    },
    Admit {
        item: devcoordinator2_worker::QueueItem,
    },
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Admission {
    pub granted: bool,
    pub health: Option<Health>,
}

// MCP clients require an object with named fields at the top level. Keep
// the generated, closed oneOf branches so each action still requires and
// accepts exactly its own fields.
fn strict_action(schema: &mut schemars::Schema) {
    use serde_json::{Map, json};
    let mut fields = Map::new();
    let mut actions = Vec::new();
    for variant in schema
        .get("oneOf")
        .and_then(|v| v.as_array())
        .expect("tagged action")
    {
        let properties = variant["properties"].as_object().expect("action fields");
        actions.push(properties["action"]["const"].clone());
        fields.extend(properties.clone());
    }
    fields.insert("action".into(), json!({"type":"string","enum":actions}));
    schema.insert("type".into(), json!("object"));
    schema.insert("required".into(), json!(["action"]));
    schema.insert("properties".into(), fields.into());
    schema.insert("additionalProperties".into(), false.into());
}
