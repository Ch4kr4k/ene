//! The window's subscription to agent events (was in `ene_desktop::agent`).

use ene_desktop::agent::{take_events, AgentEvent};
use iced::futures::SinkExt;

/// The stream behind the app's subscription: every agent event, in order.
pub fn events() -> impl iced::futures::Stream<Item = AgentEvent> {
    iced::stream::channel(100, async |mut output| {
        let Some(mut receiver) = take_events() else {
            return;
        };
        while let Some(event) = receiver.recv().await {
            if output.send(event).await.is_err() {
                break;
            }
        }
    })
}
