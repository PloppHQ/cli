//! One error type for every command: a fixed `code` for programs, a `message` for people.
use serde_json::{json, Value};

/// Exit codes (README "Exit codes").
pub const EXIT_FAILED: u8 = 1;
pub const EXIT_NOT_RUNNING: u8 = 3;

#[derive(Debug, Clone, PartialEq)]
pub struct Fail {
    pub code: String,
    pub message: String,
    pub details: Option<Value>,
}

impl Fail {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into(), details: None }
    }

    /// The exit code: 3 when Plopp does not run, else 1.
    pub fn exit_code(&self) -> u8 {
        if self.code == "not_running" { EXIT_NOT_RUNNING } else { EXIT_FAILED }
    }

    /// `{"error":{"code","message","details"?}}` for `--json`.
    pub fn to_json(&self) -> Value {
        let mut error = json!({ "code": self.code, "message": self.message });
        if let Some(d) = &self.details {
            error["details"] = d.clone();
        }
        json!({ "error": error })
    }
}

impl From<std::io::Error> for Fail {
    fn from(e: std::io::Error) -> Self {
        Fail::new("io", e.to_string())
    }
}
