#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 1 ]]; then
    echo "Usage: $0 OUTPUT_DIRECTORY" >&2
    exit 2
fi

mkdir -p -- "$1"
METHEUS_CONVERSATION_CAPTURE_DIR=$(cd -- "$1" && pwd -P)
export METHEUS_CONVERSATION_CAPTURE_DIR
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../../.."

fixtures=(
    observational_memory::a_committed_prefix_is_observed_without_blocking_chat_or_rewriting_history
    a_disconnected_stream_keeps_its_turn_and_accepts_an_overlap
    work_control::a_correction_updates_one_lookup_when_the_obsolete_result_returns_late
    recovery::restart_resumes_queued_work_and_requires_explicit_retry_of_unanswered_work
    subagent_reports::interactive_subagent_failures_are_delivered_once_and_retired_from_history
    scheduled_tasks::scheduled_task_restores_at_deadline_and_publishes_one_final_report_during_chat
)

for fixture in "${fixtures[@]}"; do
    capture="$METHEUS_CONVERSATION_CAPTURE_DIR/${fixture//::/-}.jsonl"
    if [[ -e "$capture" || -L "$capture" ]]; then
        echo "Capture already exists: $capture" >&2
        exit 1
    fi
    cargo test --locked -p metheus-agent-daemon --test conversation "$fixture" -- --exact
    if [[ ! -s "$capture" ]]; then
        echo "Missing provider capture for $fixture" >&2
        exit 1
    fi
done
