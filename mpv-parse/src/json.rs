use serde_json::Value;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum JsonParseError {
    #[error("invalid JSON: {0}")]
    Syntax(#[from] serde_json::Error),
    #[error("JSON nesting depth exceeded maximum ({0})")]
    DepthExceeded(u32),
}

pub fn parse_bounded_json(input: &str, max_depth: u32) -> Result<Value, JsonParseError> {
    let val: Value = serde_json::from_str(input)?;
    check_depth(&val, 0, max_depth)?;
    Ok(val)
}

fn check_depth(val: &Value, depth: u32, max_depth: u32) -> Result<(), JsonParseError> {
    if depth > max_depth {
        return Err(JsonParseError::DepthExceeded(max_depth));
    }
    match val {
        Value::Array(items) => {
            for item in items {
                check_depth(item, depth + 1, max_depth)?;
            }
        }
        Value::Object(map) => {
            for v in map.values() {
                check_depth(v, depth + 1, max_depth)?;
            }
        }
        _ => {}
    }
    Ok(())
}
