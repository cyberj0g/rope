use std::{
    fmt,
    io::{self, Write},
    sync::atomic::{AtomicBool, Ordering},
};

use crate::{core::state::Snapshot, runtime::Event};

static ENABLED: AtomicBool = AtomicBool::new(false);

pub fn init(headless: bool) {
    ENABLED.store(headless, Ordering::Relaxed);
}

pub fn write(level: &str, scope: &str, message: impl fmt::Display) {
    if ENABLED.load(Ordering::Relaxed) {
        let message = message.to_string().replace(['\r', '\n'], " ");
        let _ = writeln!(
            io::stderr().lock(),
            "{} {level} [{scope}] {message}",
            chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ"),
        );
    }
}

pub(crate) fn event(event: &Event, snapshot: &Snapshot) {
    if ENABLED.load(Ordering::Relaxed)
        && let Some((level, message)) = event_message(event, snapshot)
    {
        write(level, &snapshot.session_id, message);
    }
}

pub(crate) async fn persist_error(
    directory: &std::path::Path,
    session_id: &str,
    event: &Event,
    request: Option<&str>,
) -> anyhow::Result<()> {
    use tokio::io::AsyncWriteExt;

    let mut entry = match event {
        Event::Retrying {
            seconds,
            attempt,
            error,
        } => serde_json::json!({
            "type": "retry", "error": error, "retry": attempt, "delay_seconds": seconds,
        }),
        Event::Error(error) => serde_json::json!({"type": "error", "error": error}),
        _ => return Ok(()),
    };
    entry["timestamp"] = chrono::Utc::now().to_rfc3339().into();
    entry["session_id"] = session_id.into();
    entry["request_id"] = request.into();
    if let Some(id) = request {
        entry["request_body"] = format!("requests/{id}.body.json").into();
        entry["replay_script"] = format!("requests/{id}.replay.sh").into();
    }
    let mut options = tokio::fs::OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(directory.join("errors.jsonl")).await?;
    let mut line = serde_json::to_vec(&entry)?;
    line.push(b'\n');
    file.write_all(&line).await?;
    Ok(())
}

fn event_message(event: &Event, snapshot: &Snapshot) -> Option<(&'static str, String)> {
    let message = match event {
        Event::OperationStarted { id, compacting } => format!(
            "{} started: {id}",
            if *compacting { "compaction" } else { "turn" }
        ),
        Event::ModelRequestStarted(model) => format!("requesting model {model}"),
        Event::ResponseStarted => "model response streaming".into(),
        Event::ModelResponseFinished {
            output_tokens,
            duration,
        } => format!(
            "model response finished: {output_tokens} output tokens in {:.1}s",
            duration.as_secs_f64()
        ),
        Event::ToolStarted { call_id } | Event::ToolResult { call_id, .. } => {
            let block = snapshot.blocks.iter().rev().find(|block| {
                block
                    .tool
                    .as_ref()
                    .is_some_and(|tool| tool.call_id.as_ref() == Some(call_id))
            })?;
            let name = &block.tool.as_ref()?.name;
            match event {
                Event::ToolResult { success, .. } => {
                    return Some((
                        if *success { "INFO" } else { "ERROR" },
                        format!(
                            "tool {name} ({call_id}) {} in {:.1}s",
                            if *success { "finished" } else { "failed" },
                            block.timer.value().as_secs_f64()
                        ),
                    ));
                }
                _ => format!("tool {name} ({call_id}) started"),
            }
        }
        Event::ApprovalRequested { call, .. } => {
            return Some((
                "WARN",
                format!(
                    "waiting for approval: {} ({}) — approve in a connected client",
                    call.name, call.id
                ),
            ));
        }
        Event::ApprovalResolved { tool, decision, .. } => {
            format!("approval for {tool}: {decision:?}")
        }
        Event::Retrying {
            seconds,
            attempt,
            error,
        } => {
            return Some((
                "WARN",
                format!("model request failed (retry {attempt}); retrying in {seconds}s: {error}"),
            ));
        }
        Event::CompactionStarted => "compacting context".into(),
        Event::ContextCompacted { .. } => "context compacted".into(),
        Event::GenerationFinished { .. } => format!(
            "turn finished; session total: {} tokens",
            snapshot.state.total_tokens
        ),
        Event::GenerationCancelled => "turn cancelled".into(),
        Event::Notice(message) => return Some(("WARN", message.clone())),
        Event::Error(message) => return Some(("ERROR", message.clone())),
        _ => return None,
    };
    Some(("INFO", message))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{core::state::Projection, runtime::ToolCall};

    #[tokio::test]
    async fn persists_retries_and_errors_with_replay_references() {
        let directory = tempfile::tempdir().unwrap();
        for event in [
            Event::Retrying {
                seconds: 2,
                attempt: 1,
                error: "connection reset by peer".into(),
            },
            Event::Error("request failed".into()),
            Event::TextDelta("not logged".into()),
        ] {
            persist_error(directory.path(), "session", &event, Some("request-1"))
                .await
                .unwrap();
        }
        let log = tokio::fs::read_to_string(directory.path().join("errors.jsonl"))
            .await
            .unwrap();
        let entries: Vec<serde_json::Value> = log
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["error"], "connection reset by peer");
        assert_eq!(entries[0]["retry"], 1);
        assert_eq!(entries[0]["delay_seconds"], 2);
        assert_eq!(entries[0]["session_id"], "session");
        assert_eq!(entries[0]["request_body"], "requests/request-1.body.json");
        assert_eq!(entries[0]["replay_script"], "requests/request-1.replay.sh");
        assert!(entries[0]["timestamp"].is_string());
        assert_eq!(entries[1]["type"], "error");
        assert_eq!(entries[1]["error"], "request failed");
    }

    #[test]
    fn retry_logs_include_the_error_chain_and_attempt() {
        let projection = Projection::new("logs".into());
        let event = Event::Retrying {
            seconds: 5,
            attempt: 2,
            error: "send completion request: connection closed".into(),
        };
        let (level, message) = event_message(&event, &projection.snapshot).unwrap();
        assert_eq!(level, "WARN");
        assert_eq!(
            message,
            "model request failed (retry 2); retrying in 5s: send completion request: connection closed"
        );
    }

    #[test]
    fn tool_lifecycle_logs_status_without_arguments_or_output() {
        let mut projection = Projection::new("logs".into());
        let call = ToolCall {
            id: "call-1".into(),
            name: "shell".into(),
            arguments: serde_json::json!({"command": "private command"}),
        };
        for event in [
            Event::ToolCallDelta {
                index: 0,
                name: Some(call.name.clone()),
                arguments: call.arguments.to_string(),
            },
            Event::ToolCallFinished {
                index: 0,
                call: call.clone(),
            },
        ] {
            projection.apply(&event);
            assert!(event_message(&event, &projection.snapshot).is_none());
        }
        for (event, level, expected) in [
            (
                Event::ApprovalRequested {
                    approval_id: "approval-1".into(),
                    call,
                },
                "WARN",
                "waiting for approval: shell (call-1)",
            ),
            (
                Event::ToolStarted {
                    call_id: "call-1".into(),
                },
                "INFO",
                "tool shell (call-1) started",
            ),
            (
                Event::ToolResult {
                    call_id: "call-1".into(),
                    output: "private output".into(),
                    success: false,
                    diff: None,
                },
                "ERROR",
                "tool shell (call-1) failed",
            ),
        ] {
            projection.apply(&event);
            let (actual_level, message) = event_message(&event, &projection.snapshot).unwrap();
            assert_eq!(actual_level, level);
            assert!(message.contains(expected), "{message}");
            assert!(!message.contains("private"));
        }
        for event in [
            Event::TextDelta("private response".into()),
            Event::ReasoningDelta("private reasoning".into()),
            Event::ToolOutputDelta {
                call_id: "call-1".into(),
                delta: "private output".into(),
            },
        ] {
            assert!(event_message(&event, &projection.snapshot).is_none());
        }
    }
}
