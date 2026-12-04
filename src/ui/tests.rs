use ratatui::{buffer::Buffer, widgets::Widget};

use super::*;
use crate::{event::AgentEvent, usage::ProcessUsage};

fn bottom_border(session: &AgentSession) -> String {
    bottom_border_at(session, 80)
}

fn bottom_border_at(session: &AgentSession, width: u16) -> String {
    let area = Rect::new(0, 0, width, 6);
    let mut buffer = Buffer::empty(area);
    agent_panel(" Coding Agent ", session, area).render(area, &mut buffer);
    (0..area.width)
        .map(|x| buffer[(x, area.bottom() - 1)].symbol())
        .collect()
}

#[test]
fn bottom_border_shows_tokens_and_live_process() {
    let mut session = AgentSession::new();
    session.handle_event(AgentEvent::TokensUsed(TokenUsage { input: 12_340, cached_input: 11_900, output: 1_234 }));
    session.handle_event(AgentEvent::ProcessSampled(ProcessUsage { cpu_percent: 34.4, rss_kib: 120 * 1024 }));
    assert!(bottom_border(&session).ends_with("─ CPU 34% · 120 MB │ 12.3k in (11.9k cached) · 1.2k out ┘"));

    session.handle_event(AgentEvent::Completed);
    assert!(bottom_border(&session).ends_with("─ 12.3k in (11.9k cached) · 1.2k out ┘"));
}

#[test]
fn bottom_border_shows_process_alone_and_large_values() {
    let mut session = AgentSession::new();
    session.handle_event(AgentEvent::ProcessSampled(ProcessUsage { cpu_percent: 150.0, rss_kib: 1536 * 1024 }));
    assert!(bottom_border(&session).ends_with("─ CPU 150% · 1.5 GB ┘"));

    session.handle_event(AgentEvent::TokensUsed(TokenUsage { input: 2_500_000, cached_input: 999, output: 0 }));
    assert!(bottom_border(&session).ends_with("─ CPU 150% · 1.5 GB │ 2.5M in (999 cached) · 0 out ┘"));
}

#[test]
fn narrow_panels_drop_token_detail_before_process_usage() {
    let mut session = AgentSession::new();
    session.handle_event(AgentEvent::TokensUsed(TokenUsage { input: 12_340, cached_input: 11_900, output: 1_234 }));
    session.handle_event(AgentEvent::ProcessSampled(ProcessUsage { cpu_percent: 34.4, rss_kib: 120 * 1024 }));
    assert_eq!(bottom_border_at(&session, 50), format!("└{} CPU 34% · 120 MB │ 12.3k in · 1.2k out ┘", "─".repeat(8)));
    assert_eq!(bottom_border_at(&session, 30), format!("└{} CPU 34% · 120 MB ┘", "─".repeat(10)));
    assert_eq!(bottom_border_at(&session, 12), format!("└{}┘", "─".repeat(10)));

    session.handle_event(AgentEvent::Completed);
    assert_eq!(bottom_border_at(&session, 30), format!("└{} 12.3k in · 1.2k out ┘", "─".repeat(7)));
}

#[test]
fn token_counts_that_round_to_a_thousand_k_show_as_millions() {
    let mut session = AgentSession::new();
    session.handle_event(AgentEvent::TokensUsed(TokenUsage { input: 999_950, cached_input: 999_949, output: 999_999 }));
    assert!(bottom_border(&session).ends_with("─ 1.0M in (999.9k cached) · 1.0M out ┘"));
}

#[test]
fn bottom_border_is_plain_without_usage() {
    let session = AgentSession::new();
    assert_eq!(bottom_border(&session), format!("└{}┘", "─".repeat(78)));
}
