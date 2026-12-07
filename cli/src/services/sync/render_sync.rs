use anyhow::{Context, Result};
use serde_json::json;

use crate::services::output_format::OutputFormat;
use crate::services::style;
use crate::services::sync::sync::{AgentTraceSyncReport, StreamSyncReport};
use crate::services::sync::NAME;

const COMPLETE_HEADING: &str = "Agent Trace sync complete.";
const ALREADY_SYNCED_HEADING: &str = "Agent Trace already synced.";

pub fn render(report: &AgentTraceSyncReport, format: OutputFormat) -> Result<String> {
    match format {
        OutputFormat::Text => Ok(render_text(report)),
        OutputFormat::Json => render_json(report),
    }
}

fn render_text(report: &AgentTraceSyncReport) -> String {
    let uploaded = [
        report.streams.messages.uploaded,
        report.streams.parts.uploaded,
        report.streams.agent_traces.uploaded,
        report.streams.agent_observations.uploaded,
    ];
    let heading = if uploaded.iter().all(|count| *count == 0) {
        ALREADY_SYNCED_HEADING
    } else {
        COMPLETE_HEADING
    };

    style::heading(heading)
}

fn render_json(report: &AgentTraceSyncReport) -> Result<String> {
    let payload = json!({
        "status": "ok",
        "command": NAME,
        "streams": {
            "messages": stream_json(&report.streams.messages),
            "parts": stream_json(&report.streams.parts),
            "agentTraces": stream_json(&report.streams.agent_traces),
            "agentObservations": stream_json(&report.streams.agent_observations),
        },
    });

    serde_json::to_string_pretty(&payload).context("failed to serialize sync report to JSON")
}

fn stream_json(stream: &StreamSyncReport) -> serde_json::Value {
    json!({
        "uploaded": stream.uploaded,
        "initialCursor": stream.initial_cursor,
        "finalCursor": stream.final_cursor,
        "batches": stream.batches,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::{render, render_text, ALREADY_SYNCED_HEADING, COMPLETE_HEADING};
    use crate::services::output_format::OutputFormat;
    use crate::services::sync::sync::{AgentTraceSyncReport, StreamSyncReport, StreamSyncReports};

    fn stream(uploaded: usize) -> StreamSyncReport {
        StreamSyncReport {
            uploaded,
            initial_cursor: 0,
            final_cursor: i64::try_from(uploaded).expect("small count"),
            batches: usize::from(uploaded > 0),
        }
    }

    fn report(uploaded: [usize; 4]) -> AgentTraceSyncReport {
        AgentTraceSyncReport {
            repository_id: "repo".to_string(),
            source_instance_id: "source".to_string(),
            streams: StreamSyncReports {
                messages: stream(uploaded[0]),
                parts: stream(uploaded[1]),
                agent_traces: stream(uploaded[2]),
                agent_observations: stream(uploaded[3]),
            },
        }
    }

    #[test]
    fn json_report_lists_the_four_synchronized_streams() {
        let report = report([3, 0, 0, 2]);

        let rendered = render(&report, OutputFormat::Json).expect("render json");
        let rendered: Value = serde_json::from_str(&rendered).expect("valid json");

        assert_eq!(
            rendered["streams"],
            json!({
                "messages": {"uploaded": 3, "initialCursor": 0, "finalCursor": 3, "batches": 1},
                "parts": {"uploaded": 0, "initialCursor": 0, "finalCursor": 0, "batches": 0},
                "agentTraces": {"uploaded": 0, "initialCursor": 0, "finalCursor": 0, "batches": 0},
                "agentObservations": {"uploaded": 2, "initialCursor": 0, "finalCursor": 2, "batches": 1},
            })
        );
    }

    #[test]
    fn text_heading_reports_already_synced_only_when_all_four_streams_uploaded_nothing() {
        assert!(render_text(&report([0, 0, 0, 0])).contains(ALREADY_SYNCED_HEADING));
        assert!(render_text(&report([0, 0, 0, 1])).contains(COMPLETE_HEADING));
        assert!(render_text(&report([1, 0, 0, 0])).contains(COMPLETE_HEADING));
    }
}
