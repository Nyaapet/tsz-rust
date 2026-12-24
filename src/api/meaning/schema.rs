//! Change the published schema without re-deserializing the generated OpenAPI:
//! utoipa's untagged RefOr variants do not round-trip every v3 schema.
use super::{public_name, rules::CONTRACT};
use http::Method;
use utoipa::openapi::{
    Content, OpenApi, RefOr, Required,
    path::{ParameterBuilder, ParameterIn},
    schema::{AdditionalProperties, ArrayItems, ObjectBuilder, Schema, Type},
};

pub(crate) struct PublicContract;

fn name(text: &mut String) {
    if text.contains("sense") || text.contains("Sense") {
        *text = public_name(text);
    }
}

fn annotate(text: &mut Option<String>) {
    if let Some(text) = text {
        name(text);
    }
}

fn schema(node: &mut RefOr<Schema>) {
    match node {
        RefOr::Ref(r) => {
            name(&mut r.ref_location);
            name(&mut r.description);
            name(&mut r.summary);
        }
        RefOr::T(Schema::Object(obj)) => {
            annotate(&mut obj.description);
            for value in obj.enum_values.iter_mut().flatten() {
                if let serde_json::Value::String(s) = value {
                    name(s);
                }
            }
            obj.required.iter_mut().for_each(name);
            if let Some(AdditionalProperties::RefOr(sub)) = obj.additional_properties.as_deref_mut()
            {
                schema(sub);
            }
            for (mut key, mut sub) in std::mem::take(&mut obj.properties) {
                name(&mut key);
                schema(&mut sub);
                assert!(
                    obj.properties.insert(key, sub).is_none(),
                    "conflicting API properties"
                );
            }
        }
        RefOr::T(Schema::Array(array)) => {
            annotate(&mut array.description);
            if let ArrayItems::RefOrSchema(item) = &mut array.items {
                schema(item);
            }
        }
        RefOr::T(Schema::OneOf(one)) => one.items.iter_mut().for_each(schema),
        RefOr::T(Schema::AllOf(all)) => all.items.iter_mut().for_each(schema),
        RefOr::T(Schema::AnyOf(any)) => any.items.iter_mut().for_each(schema),
        _ => {}
    }
}
fn content(c: &mut RefOr<Content>) {
    if let RefOr::T(c) = c
        && let Some(s) = &mut c.schema
    {
        schema(s);
    }
}

fn version_header() -> utoipa::openapi::path::Parameter {
    ParameterBuilder::new()
        .name("X-TSZ-Meaning")
        .parameter_in(ParameterIn::Header)
        .required(Required::True)
        .description(Some("Use the documented meaning vocabulary. Clients without this header receive the legacy representation."))
        .schema(Some(ObjectBuilder::new()
            .schema_type(Type::String)
            .enum_values(Some(["v1"]))
            .default(Some(serde_json::json!("v1")))
            .build()))
        .build()
}

impl utoipa::Modify for PublicContract {
    fn modify(&self, doc: &mut OpenApi) {
        if let Some(components) = &mut doc.components {
            for (mut key, mut sub) in std::mem::take(&mut components.schemas) {
                name(&mut key);
                schema(&mut sub);
                assert!(
                    components.schemas.insert(key, sub).is_none(),
                    "conflicting API schema names"
                );
            }
        }
        for (mut path, mut methods) in std::mem::take(&mut doc.paths.paths) {
            name(&mut path);
            for (method, operation) in [
                (Method::GET, &mut methods.get),
                (Method::POST, &mut methods.post),
                (Method::PUT, &mut methods.put),
                (Method::PATCH, &mut methods.patch),
                (Method::DELETE, &mut methods.delete),
                (Method::HEAD, &mut methods.head),
                (Method::OPTIONS, &mut methods.options),
                (Method::TRACE, &mut methods.trace),
            ] {
                let Some(op) = operation else {
                    continue;
                };
                // Exclude generic ProblemDetails shared by unrelated operations.
                // The three assistant routes also negotiate structured output
                // outside the one-shot JSON schema (templates and field paths).
                if CONTRACT.operation(&path, &method).is_some()
                    || (method == Method::POST
                        && matches!(
                            path.as_str(),
                            "/api/v1/admin/lexicon-next/studio/chat"
                                | "/api/v1/admin/lexicon-next/studio/estimate"
                                | "/api/v1/admin/lexicon/assistant"
                        ))
                {
                    op.parameters
                        .get_or_insert_default()
                        .push(RefOr::T(version_header()));
                }
                annotate(&mut op.operation_id);
                annotate(&mut op.description);
                annotate(&mut op.summary);
                for param in op.parameters.iter_mut().flatten() {
                    if let RefOr::T(p) = param {
                        name(&mut p.name);
                        annotate(&mut p.description);
                        p.schema.iter_mut().for_each(schema);
                    }
                }
                if let Some(RefOr::T(body)) = &mut op.request_body {
                    body.content.values_mut().for_each(content);
                }
                for output in op.responses.responses.values_mut() {
                    if let RefOr::T(response) = output {
                        name(&mut response.description);
                        response.content.values_mut().for_each(content);
                    }
                }
            }
            assert!(
                doc.paths.paths.insert(path, methods).is_none(),
                "conflicting API paths"
            );
        }
        doc.info.description.get_or_insert_default().push_str(
            " 词义接口使用 X-TSZ-Meaning: v1，本文描述该版本。未携带时返回旧版结构；新旧字段不得混用。"
        );
    }
}
