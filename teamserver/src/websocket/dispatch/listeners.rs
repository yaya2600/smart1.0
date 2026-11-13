//! Operator WebSocket handlers for listener lifecycle commands
//! (`ListenerNew`, `ListenerEdit`, `ListenerRemove`, `ListenerMark`).

use red_cell_common::operator::{ListenerInfo, ListenerMarkInfo, Message, NameInfo};

use crate::{
    Database, EventBus, ListenerEventAction, ListenerManager, action_from_mark,
    listener_config_from_operator, listener_error_event, listener_event_for_action,
    listener_removed_event, operator_requests_start,
};

pub(super) async fn handle_listener_new(
    listeners: &ListenerManager,
    events: &EventBus,
    _database: &Database,
    session: &crate::websocket::LocalOperator,
    message: Message<ListenerInfo>,
) {
    let name = message.info.name.clone().unwrap_or_default();
    match listener_config_from_operator(&message.info) {
        Ok(config) => match listeners.create(config).await {
            Ok(summary) => {
                events.broadcast(listener_event_for_action(
                    &session.username,
                    &summary,
                    ListenerEventAction::Created,
                ));

                if operator_requests_start(&message.info) {
                    match listeners.start(&summary.name).await {
                        Ok(started) => {
                            events.broadcast(listener_event_for_action(
                                &session.username,
                                &started,
                                ListenerEventAction::Started,
                            ));
                        }
                        Err(error) => {
                            events.broadcast(listener_error_event(
                                &session.username,
                                &summary.name,
                                &error,
                            ));
                        }
                    }
                }
            }
            Err(error) => {
                events.broadcast(listener_error_event(&session.username, &name, &error));
            }
        },
        Err(error) => {
            events.broadcast(listener_error_event(&session.username, &name, &error));
        }
    }
}

pub(super) async fn handle_listener_edit(
    listeners: &ListenerManager,
    events: &EventBus,
    _database: &Database,
    session: &crate::websocket::LocalOperator,
    message: Message<ListenerInfo>,
) {
    let name = message.info.name.clone().unwrap_or_default();
    match listener_config_from_operator(&message.info) {
        Ok(config) => match listeners.update(config).await {
            Ok(summary) => {
                events.broadcast(listener_event_for_action(
                    &session.username,
                    &summary,
                    ListenerEventAction::Updated,
                ));
            }
            Err(error) => {
                events.broadcast(listener_error_event(&session.username, &name, &error));
            }
        },
        Err(error) => {
            events.broadcast(listener_error_event(&session.username, &name, &error));
        }
    }
}

pub(super) async fn handle_listener_remove(
    listeners: &ListenerManager,
    events: &EventBus,
    _database: &Database,
    session: &crate::websocket::LocalOperator,
    message: Message<NameInfo>,
) {
    let name = message.info.name;
    match listeners.delete(&name).await {
        Ok(()) => {
            events.broadcast(listener_removed_event(&session.username, &name));
        }
        Err(error) => {
            events.broadcast(listener_error_event(&session.username, &name, &error));
        }
    }
}

pub(super) async fn handle_listener_mark(
    listeners: &ListenerManager,
    events: &EventBus,
    _database: &Database,
    session: &crate::websocket::LocalOperator,
    message: Message<ListenerMarkInfo>,
) {
    let name = message.info.name.clone();
    let result = match action_from_mark(&message.info.mark) {
        Ok(ListenerEventAction::Started) => listeners.start(&message.info.name).await,
        Ok(ListenerEventAction::Stopped) => listeners.stop(&message.info.name).await,
        Ok(ListenerEventAction::Created | ListenerEventAction::Updated) => unreachable!(),
        Err(error) => Err(error),
    };

    match result {
        Ok(summary) => {
            let action = if summary.state.status == crate::ListenerStatus::Running {
                ListenerEventAction::Started
            } else {
                ListenerEventAction::Stopped
            };
            events.broadcast(listener_event_for_action(&session.username, &summary, action));
        }
        Err(error) => {
            events.broadcast(listener_error_event(&session.username, &name, &error));
        }
    }
}
