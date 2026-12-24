//! Agent envelopes contain private context plus a DTO-shaped generation scope.
//! Keep stored worker requests stable so an in-flight task can resume after
//! deployment without changing its identity or its provider evidence.
use super::{
    json::UniqueJson,
    rules::{CONTRACT, Direction},
};
use serde_json::Value;

pub(crate) fn agent_request(body: &str) -> Result<String, ()> {
    let mut envelope: Value = serde_json::from_str(body).map_err(|_| ())?;
    let scope = if envelope.get("generation").is_some() {
        &mut envelope["generation"]["scope"]
    } else {
        &mut envelope["scope"]
    };
    let map = scope.as_object_mut().ok_or(())?;
    let rows = map.remove("senses").ok_or(())?;
    if map.insert("meanings".into(), rows).is_some() {
        return Err(());
    }
    for section in map
        .get_mut("sections")
        .and_then(Value::as_array_mut)
        .ok_or(())?
    {
        if section == "senses" {
            *section = Value::String("meanings".into());
        }
    }
    if let Some(mut hints) = map.remove("example_sense_hints") {
        for hint in hints.as_array_mut().ok_or(())? {
            let row = hint.as_object_mut().ok_or(())?;
            let indexes = row.remove("senses").ok_or(())?;
            if row.insert("meanings".into(), indexes).is_some() {
                return Err(());
            }
        }
        if map.insert("example_meaning_hints".into(), hints).is_some() {
            return Err(());
        }
    }
    Ok(envelope.to_string())
}

pub(crate) fn agent_response<T: serde::de::DeserializeOwned>(
    bytes: &[u8],
    candidates: bool,
) -> Result<T, ()> {
    let UniqueJson(mut value) = serde_json::from_slice(bytes).map_err(|_| ())?;
    let shape = if candidates {
        &CONTRACT.agent_candidates
    } else {
        &CONTRACT.agent_view
    };
    shape.project(&mut value, Direction::Decode)?;
    serde_json::from_value(value).map_err(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn assistant_preserves_index_and_verbatim_sources() {
        let request = json!({"generation":{"scope":{"sections":["senses","examples"],"senses":[{"gloss":"senses"}],
            "example_sense_hints":[{"example":1,"senses":[0]}]},"materials":[{"senses":["sense"]}]},
            "question":"senses"});
        let converted: Value =
            serde_json::from_str(&agent_request(&request.to_string()).unwrap()).unwrap();
        assert_eq!(
            converted["generation"]["scope"],
            json!({"sections":["meanings","examples"],"meanings":[{"gloss":"senses"}],
            "example_meaning_hints":[{"example":1,"meanings":[0]}]})
        );
        assert_eq!(
            converted["generation"]["materials"],
            request["generation"]["materials"]
        );
        assert_eq!(converted["question"], "senses");
        let response = json!({"candidate":{"result":{"proposals":{"meanings":[],"examples":[{"meaning":0,"text":"meaning"}]},
            "steps":[{"section":"meanings"}],"sources":[{"meaning":"meaning"}]}}});
        let legacy =
            agent_response::<Value>(&serde_json::to_vec(&response).unwrap(), true).unwrap();
        assert_eq!(
            legacy["candidate"]["result"],
            json!({"proposals":{"senses":[],"examples":[{"sense":0,"text":"meaning"}]},
            "steps":[{"section":"senses"}],"sources":[{"meaning":"meaning"}]})
        );
    }
}
