use std::net::IpAddr;

use axum::extract::ws::{Message as WsMessage, WebSocket};
use tracing::{debug, warn};
use uuid::Uuid;

use super::connection::{AUTHENTICATION_FRAME_TIMEOUT, FAILED_LOGIN_DELAY, LoginRateLimiter, OperatorConnectionManager, send_login_error, send_operator_message};
use crate::{AuthError, AuthService, AuthenticationFailure, AuthenticationResult, login_failure_message, login_success_message};

pub(super) async fn handle_authentication(
    auth: &AuthService,
    connections: &OperatorConnectionManager,
    rate_limiter: &LoginRateLimiter,
    connection_id: Uuid,
    client_ip: IpAddr,
    socket: &mut WebSocket,
) -> Result<(), ()> {
    if !rate_limiter.try_acquire(client_ip).await {
        warn!(
            %connection_id,
            %client_ip,
            "login rate limit exceeded — rejecting connection"
        );
        send_login_error(socket, "", AuthenticationFailure::InvalidCredentials, connection_id)
            .await;
        return Err(());
    }

    let frame = match tokio::time::timeout(AUTHENTICATION_FRAME_TIMEOUT, socket.recv()).await {
        Ok(Some(frame)) => frame,
        Ok(None) => {
            warn!(%connection_id, "operator websocket closed before authentication");
            return Err(());
        }
        Err(_) => {
            warn!(
                %connection_id,
                timeout_secs = AUTHENTICATION_FRAME_TIMEOUT.as_secs(),
                "operator websocket authentication timed out"
            );
            if let Err(e) = socket.send(WsMessage::Close(None)).await {
                debug!(%e, "session timeout: failed to send close frame");
            }
            return Err(());
        }
    };

    let message = match frame {
        Ok(WsMessage::Text(payload)) => payload,
        Ok(WsMessage::Close(_)) => return Err(()),
        Ok(other) => {
            warn!(%connection_id, frame = ?other, "operator websocket requires text login frame");
            if let Err(e) = send_operator_message(
                socket,
                &login_failure_message("", &AuthenticationFailure::InvalidCredentials),
            )
            .await
            {
                debug!(%e, "auth: failed to send login failure for non-text frame");
            }
            if let Err(e) = socket.send(WsMessage::Close(None)).await {
                debug!(%e, "auth: failed to send close frame for non-text frame");
            }
            return Err(());
        }
        Err(error) => {
            warn!(%connection_id, %error, "failed to receive operator authentication frame");
            return Err(());
        }
    };

    let response = match auth.authenticate_message(connection_id, message.as_str()).await {
        Ok(AuthenticationResult::Success(success)) => {
            connections.authenticate(connection_id, success.username.clone()).await;
            rate_limiter.record_success(client_ip).await;
            login_success_message(&success.username, &success.token)
        }
        Ok(AuthenticationResult::Failure(failure)) => {
            tokio::time::sleep(FAILED_LOGIN_DELAY).await;
            send_login_error(socket, "", failure, connection_id).await;
            return Err(());
        }
        Err(AuthError::InvalidLoginMessage) => {
            tokio::time::sleep(FAILED_LOGIN_DELAY).await;
            send_login_error(socket, "", AuthenticationFailure::InvalidCredentials, connection_id)
                .await;
            return Err(());
        }
        Err(AuthError::InvalidMessageJson(error)) => {
            warn!(%connection_id, %error, "failed to parse operator login message");
            tokio::time::sleep(FAILED_LOGIN_DELAY).await;
            send_login_error(socket, "", AuthenticationFailure::InvalidCredentials, connection_id)
                .await;
            return Err(());
        }
        Err(
            AuthError::DuplicateUser { .. }
            | AuthError::EmptyUsername
            | AuthError::EmptyPassword
            | AuthError::OperatorNotFound { .. }
            | AuthError::ProfileOperator { .. },
        ) => {
            tokio::time::sleep(FAILED_LOGIN_DELAY).await;
            send_login_error(socket, "", AuthenticationFailure::InvalidCredentials, connection_id)
                .await;
            return Err(());
        }
        Err(AuthError::PasswordVerifier(error)) => {
            warn!(%connection_id, %error, "operator authentication verifier error");
            tokio::time::sleep(FAILED_LOGIN_DELAY).await;
            send_login_error(socket, "", AuthenticationFailure::InvalidCredentials, connection_id)
                .await;
            return Err(());
        }
        Err(AuthError::Persistence(error)) => {
            warn!(%connection_id, %error, "operator authentication backing store error");
            tokio::time::sleep(FAILED_LOGIN_DELAY).await;
            send_login_error(socket, "", AuthenticationFailure::InvalidCredentials, connection_id)
                .await;
            return Err(());
        }
    };

    if send_operator_message(socket, &response).await.is_err() {
        return Err(());
    }

    Ok(())
}
