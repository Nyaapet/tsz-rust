//! Compile the existing, closed wire contract once. Only retain paths that
//! actually contain a renamed field, enum, or structured diagnostic. A JSON
//! map, quoted text, or provider extension is never a bag of DTO fields.
use super::public_name;
use crate::openapi::InternalApiDoc;
use serde_json::Value;
use std::{collections::BTreeMap, sync::LazyLock};
use utoipa::OpenApi;

#[derive(Default, Debug)]
pub(super) struct Shape {
    items: Option<Box<Shape>>,
    fields: BTreeMap<String, Shape>,
    aliases: BTreeMap<String, String>,
    variants: BTreeMap<String, String>,
    diagnostic: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Direction {
    /// Refuse a new spelling on an unnegotiated API request.
    Legacy,
    /// Decode a v1 request or Agent response into the stable DTOs.
    Decode,
    /// Emit a v1 response or Agent request.
    Encode,
}

impl Shape {
    fn empty(&self) -> bool {
        self.items.is_none()
            && self.fields.is_empty()
            && self.aliases.is_empty()
            && self.variants.is_empty()
            && !self.diagnostic
    }

    fn collect(&mut self, node: &Value, schemas: &Value, stack: &mut Vec<String>) {
        if let Some(name) = node["$ref"]
            .as_str()
            .and_then(|r| r.strip_prefix("#/components/schemas/"))
        {
            // A future recursive DTO must opt in explicitly, never follow a cycle.
            if !stack.iter().any(|v| v == name) {
                stack.push(name.to_owned());
                self.collect(&schemas[name], schemas, stack);
                stack.pop();
            }
            return;
        }
        if let Some(items) = node.get("items") {
            let element = self.items.get_or_insert_with(Box::default);
            element.collect(items, schemas, stack);
            if element.empty() {
                self.items = None;
            }
        }
        for kind in ["oneOf", "allOf", "anyOf"] {
            for branch in node[kind].as_array().into_iter().flatten() {
                self.collect(branch, schemas, stack);
            }
        }
        for variant in node["enum"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if variant.contains("sense") {
                self.variants
                    .insert(variant.to_owned(), public_name(variant));
            }
        }
        for (key, child) in node["properties"].as_object().into_iter().flatten() {
            if key.contains("sense") {
                self.aliases.insert(key.clone(), public_name(key));
            }
            let sub = self.fields.entry(key.clone()).or_default();
            let model = stack.last().map(String::as_str).unwrap_or("");
            sub.diagnostic |= matches!(
                (model, key.as_str()),
                (
                    "ProblemDetails"
                        | "NextGrammarIssue"
                        | "NextPublicationIssue"
                        | "EntryAssistantIssue"
                        | "V3DraftValidationIssue",
                    "field"
                ) | ("ProblemMeta", "code")
                    | ("NextAgentStep", "error")
                    | (
                        "V3DraftNodeLocation" | "DraftNodeLocation" | "RetiredStableNodeV3",
                        "node_role"
                    )
            );
            sub.collect(child, schemas, stack);
            if sub.empty() {
                self.fields.remove(key);
            }
        }
    }

    pub(super) fn project(&self, value: &mut Value, direction: Direction) -> Result<(), ()> {
        // Serde can read positional structs and object-encoded unit enums.
        // Neither representation carries the named contract we negotiated.
        match value {
            Value::Object(_)
                if !self.variants.is_empty()
                    || (self.items.is_some()
                        && self.fields.is_empty()
                        && self.aliases.is_empty()) =>
            {
                return Err(());
            }
            Value::Object(map) => {
                for (old, new) in &self.aliases {
                    let (from, to) = if direction == Direction::Decode {
                        (new, old)
                    } else {
                        (old, new)
                    };
                    if map.contains_key(to) {
                        return Err(());
                    }
                    if direction != Direction::Legacy
                        && let Some(item) = map.remove(from)
                    {
                        map.insert(to.clone(), item);
                    }
                }
                for (old, sub) in &self.fields {
                    let key = if direction == Direction::Encode {
                        self.aliases.get(old).unwrap_or(old)
                    } else {
                        old
                    };
                    if let Some(item) = map.get_mut(key) {
                        sub.project(item, direction)?;
                    }
                }
            }
            Value::Array(rows) => {
                let element = self.items.as_deref().ok_or(())?;
                for row in rows {
                    element.project(row, direction)?;
                }
            }
            Value::String(text) => {
                for (old, new) in &self.variants {
                    let (from, to) = if direction == Direction::Decode {
                        (new, old)
                    } else {
                        (old, new)
                    };
                    if text == to {
                        return Err(());
                    }
                    if text == from && direction != Direction::Legacy {
                        text.clone_from(to);
                        break;
                    }
                }
                if self.diagnostic {
                    match direction {
                        Direction::Encode if text.contains("sense") => *text = public_name(text),
                        // Agent error identifiers may also be served to an old client.
                        Direction::Decode if text == "missing_meanings" => {
                            *text = "missing_senses".into()
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Operation {
    pub request: Option<Shape>,
    pub responses: BTreeMap<String, Shape>,
}

#[derive(Default)]
pub(super) struct Contract {
    operations: BTreeMap<String, BTreeMap<String, Operation>>,
    pub problem: Shape,
    pub agent_view: Shape,
    pub agent_candidates: Shape,
}

impl Contract {
    pub fn operation(&self, route: &str, method: &http::Method) -> Option<&Operation> {
        let canonical = match route {
            "/api/v1/admin/lexicon/entries/{id}/relation-meanings" => {
                "/api/v1/admin/lexicon/entries/{id}/relation-senses"
            }
            _ => route,
        };
        self.operations.get(canonical)?.get(method.as_str())
    }
}

pub(super) static CONTRACT: LazyLock<Contract> = LazyLock::new(|| {
    let spec =
        serde_json::to_value(InternalApiDoc::openapi()).expect("serializable internal contract");
    let schemas = &spec["components"]["schemas"];
    let shape = |schema: &Value| {
        let mut result = Shape::default();
        result.collect(schema, schemas, &mut vec![]);
        result
    };
    let model =
        |name: &str| shape(&serde_json::json!({"$ref": format!("#/components/schemas/{name}")}));
    let mut contract = Contract {
        problem: model("ProblemDetails"),
        agent_view: model("NextAgentResult"),
        agent_candidates: model("NextGenerationCandidates"),
        ..Default::default()
    };
    for (route, methods) in spec["paths"].as_object().unwrap() {
        for (method, operation) in methods.as_object().unwrap() {
            let mut op = Operation::default();
            let request = shape(&operation["requestBody"]["content"]["application/json"]["schema"]);
            if !request.empty() {
                op.request = Some(request);
            }
            for (status, response) in operation["responses"].as_object().into_iter().flatten() {
                let output = shape(&response["content"]["application/json"]["schema"]);
                if !output.empty() {
                    op.responses.insert(status.clone(), output);
                }
            }
            if op.request.is_some() || !op.responses.is_empty() {
                contract
                    .operations
                    .entry(route.clone())
                    .or_default()
                    .insert(method.to_ascii_uppercase(), op);
            }
        }
    }
    contract
});
