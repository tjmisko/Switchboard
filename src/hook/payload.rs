//! Reads a hook payload without holding what no parser uses.

use serde::{
    Deserialize, Deserializer,
    de::{IgnoredAny, MapAccess, SeqAccess, Visitor},
};
use serde_json::{Map, Value};
use std::{
    fmt,
    io::{self, BufReader, Read},
};

const MAX_BYTES: u64 = 64 << 20;
const TOOL_INPUT: [&str; 4] = ["command", "file_path", "notebook_path", "path"];
const TOOL_RESPONSE: [&str; 5] = [
    "status",
    "backgroundTaskId",
    "taskType",
    "agentId",
    "taskId",
];

// Reads `input` to its end, so the harness never sees a closed pipe.
pub fn read(mut input: impl Read) -> Option<Value> {
    let payload = serde_json::from_reader(BufReader::new(input.by_ref().take(MAX_BYTES)));
    let _ = io::copy(&mut input, &mut io::sink());
    payload.ok().map(|Payload(value)| value)
}

struct Payload(Value);

impl<'de> Deserialize<'de> for Payload {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(Fields).map(Payload)
    }
}

struct Fields;

impl<'de> Visitor<'de> for Fields {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a hook payload")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut out = Map::new();
        while let Some(name) = map.next_key::<String>()? {
            let value = match name.as_str() {
                "tool_input" => map.next_value::<Input>()?.0,
                "tool_response" => map.next_value::<Response>()?.0,
                _ => map.next_value()?,
            };
            out.insert(name, value);
        }
        Ok(out.into())
    }
}

struct Input(Value);
struct Response(Value);

impl<'de> Deserialize<'de> for Input {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(Named(&TOOL_INPUT)).map(Input)
    }
}

impl<'de> Deserialize<'de> for Response {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer
            .deserialize_any(Named(&TOOL_RESPONSE))
            .map(Response)
    }
}

// Keeps only the named strings of an object. Anything else becomes null.
struct Named(&'static [&'static str]);

impl<'de> Visitor<'de> for Named {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("any value")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut out = Map::new();
        while let Some(name) = map.next_key::<String>()? {
            if !self.0.contains(&name.as_str()) {
                map.next_value::<IgnoredAny>()?;
                continue;
            }
            if let value @ Value::String(_) = map.next_value()? {
                out.insert(name, value);
            }
        }
        Ok(out.into())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(Value::Null)
    }

    fn visit_bool<E>(self, _: bool) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_i64<E>(self, _: i64) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_u64<E>(self, _: u64) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_f64<E>(self, _: f64) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_str<E>(self, _: &str) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
}
