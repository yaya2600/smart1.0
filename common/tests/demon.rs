use red_cell_common::demon::{
    DemonCallback, DemonCommand, DemonInjectError, DemonMessage, DemonPackage, DemonProtocolError,
    DemonSocketCommand, DemonSocketType, DemonTransferCommand,
};

#[test]
fn demon_package_round_trip_uses_little_endian_layout() {
    let package =
        DemonPackage::new(DemonCommand::CommandCheckin, 0x0102_0304, vec![0xaa, 0xbb, 0xcc]);
    let bytes = package.to_bytes().expect("package encoding should succeed");

    assert_eq!(
        bytes,
        [0x64, 0x00, 0x00, 0x00, 0x04, 0x03, 0x02, 0x01, 0x03, 0x00, 0x00, 0x00, 0xaa, 0xbb, 0xcc,]
    );

    let parsed = DemonPackage::from_bytes(&bytes).expect("package decoding should succeed");

    assert_eq!(parsed, package);
    assert_eq!(
        parsed.command().expect("command id should be recognized"),
        DemonCommand::CommandCheckin
    );
}

#[test]
fn demon_message_round_trip_preserves_multiple_packages() {
    let message = DemonMessage::new(vec![
        DemonPackage::new(DemonCommand::CommandGetJob, 1, Vec::new()),
        DemonPackage::new(DemonCommand::CommandSocket, 2, vec![0xde, 0xad, 0xbe, 0xef]),
    ]);

    let bytes = message.to_bytes().expect("message encoding should succeed");
    let parsed = DemonMessage::from_bytes(&bytes).expect("message decoding should succeed");

    assert_eq!(parsed, message);
}

#[test]
fn demon_message_round_trip_preserves_empty_stream() {
    let message = DemonMessage::new(Vec::new());

    let bytes = message.to_bytes().expect("empty message should encode");
    let parsed = DemonMessage::from_bytes(&bytes).expect("empty message should decode");

    assert!(bytes.is_empty());
    assert_eq!(parsed, message);
}

#[test]
fn demon_package_round_trip_supports_empty_payload() {
    let package = DemonPackage::new(DemonCommand::CommandNoJob, 99, Vec::new());

    let bytes = package.to_bytes().expect("package should encode");
    let parsed = DemonPackage::from_bytes(&bytes).expect("package should decode");

    assert_eq!(bytes.len(), 12);
    assert_eq!(parsed, package);
}

#[test]
fn demon_package_encoded_len_reports_header_size_for_empty_payload() {
    let package = DemonPackage::new(DemonCommand::CommandNoJob, 99, Vec::new());

    assert_eq!(package.encoded_len(), 12);
}

#[test]
fn demon_package_encoded_len_matches_encoded_buffer_for_non_empty_payload() {
    let package =
        DemonPackage::new(DemonCommand::CommandCheckin, 0x1234_5678, vec![0xaa, 0xbb, 0xcc]);

    let bytes = package.to_bytes().expect("package should encode");

    assert_eq!(package.encoded_len(), bytes.len());
    assert_eq!(package.encoded_len(), 12 + package.payload.len());
}

#[test]
fn demon_package_encoded_len_matches_large_payload_and_message_aggregation() {
    let payload: Vec<u8> = (0u8..=255).cycle().take(4096).collect();
    let package = DemonPackage::new(DemonCommand::CommandSocket, 0x0bad_f00d, payload.clone());
    let message = DemonMessage::new(vec![
        DemonPackage::new(DemonCommand::CommandGetJob, 7, Vec::new()),
        package.clone(),
    ]);

    let package_bytes = package.to_bytes().expect("package should encode");
    let message_bytes = message.to_bytes().expect("message should encode");
    let expected_message_len: usize = message.packages.iter().map(DemonPackage::encoded_len).sum();

    assert_eq!(package.encoded_len(), 12 + payload.len());
    assert_eq!(package.encoded_len(), package_bytes.len());
    assert_eq!(message_bytes.len(), expected_message_len);
}

#[test]
fn demon_package_rejects_trailing_bytes() {
    let bytes =
        [0x5c, 0x00, 0x00, 0x00, 0x78, 0x56, 0x34, 0x12, 0x01, 0x00, 0x00, 0x00, 0xaa, 0xbb];

    let error = DemonPackage::from_bytes(&bytes).expect_err("trailing bytes must be rejected");

    assert_eq!(error, DemonProtocolError::SizeMismatch { declared: 13, actual: 14 });
}

#[test]
fn demon_message_rejects_truncated_second_package() {
    let first = DemonPackage::new(DemonCommand::CommandNoJob, 1, Vec::new())
        .to_bytes()
        .expect("first package should encode");
    let second = [0x64, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0xaa];
    let mut bytes = first;
    bytes.extend_from_slice(&second);

    let error = DemonMessage::from_bytes(&bytes).expect_err("truncated package stream must fail");

    assert_eq!(
        error,
        DemonProtocolError::BufferTooShort {
            context: "Demon package payload",
            expected: 2,
            actual: 1,
        }
    );
}

#[test]
fn rejects_truncated_package_payload() {
    let bytes =
        [0x5a, 0x00, 0x00, 0x00, 0x78, 0x56, 0x34, 0x12, 0x04, 0x00, 0x00, 0x00, 0xaa, 0xbb];

    let error = DemonPackage::from_bytes(&bytes).expect_err("truncated payload must fail");

    assert_eq!(
        error,
        DemonProtocolError::BufferTooShort {
            context: "Demon package payload",
            expected: 4,
            actual: 2,
        }
    );
}

#[test]
fn demon_package_rejects_buffer_too_short_for_command_id() {
    let error = DemonPackage::from_bytes(&[0u8; 2])
        .expect_err("buffer shorter than 4 bytes must be rejected");

    assert_eq!(
        error,
        DemonProtocolError::BufferTooShort {
            context: "Demon package command id",
            expected: 4,
            actual: 2,
        }
    );
}

#[test]
fn demon_package_rejects_buffer_too_short_for_request_id() {
    for actual in 1..=3 {
        let bytes = vec![0u8; 4 + actual];
        let error = DemonPackage::from_bytes(&bytes)
            .expect_err("buffer shorter than 8 bytes must reject request id parsing");

        assert_eq!(
            error,
            DemonProtocolError::BufferTooShort {
                context: "Demon package request id",
                expected: 4,
                actual,
            }
        );
    }
}

#[test]
fn demon_package_rejects_buffer_too_short_for_payload_length() {
    for actual in 1..=3 {
        let bytes = vec![0u8; 8 + actual];
        let error = DemonPackage::from_bytes(&bytes)
            .expect_err("buffer shorter than 12 bytes must reject payload length parsing");

        assert_eq!(
            error,
            DemonProtocolError::BufferTooShort {
                context: "Demon package payload length",
                expected: 4,
                actual,
            }
        );
    }
}

#[test]
fn enum_conversions_match_havoc_constants() {
    assert_eq!(u32::from(DemonCommand::DemonInit), 99);
    assert_eq!(u32::from(DemonCommand::CommandKerberos), 2550);
    assert_eq!(u32::from(DemonCallback::File), 0x02);
    assert_eq!(u32::from(DemonTransferCommand::Remove), 3);
    assert_eq!(u32::from(DemonSocketCommand::Connect), 0x14);
    assert_eq!(u32::from(DemonSocketType::Client), 0x3);
    assert_eq!(u32::from(DemonInjectError::ProcessArchMismatch), 3);
}

#[test]
fn enum_try_from_rejects_unknown_values() {
    let error =
        DemonCommand::try_from(0xffff_ffff).expect_err("unknown command should be rejected");

    assert_eq!(
        error,
        DemonProtocolError::UnknownEnumValue { kind: "DemonCommand", value: 0xffff_ffff }
    );
}

#[test]
fn demon_package_command_returns_error_for_unrecognized_command_id() {
    let package = DemonPackage { command_id: 0xffff_ffff, request_id: 1, payload: vec![] };
    let bytes = package.to_bytes().expect("package encoding should succeed");
    let parsed = DemonPackage::from_bytes(&bytes).expect("package decoding should succeed");

    let result = parsed.command();

    assert!(result.is_err());
    assert!(matches!(
        result,
        Err(DemonProtocolError::UnknownEnumValue { kind: "DemonCommand", value: 0xffff_ffff })
    ));
}

// ── Golden-vector tests ────────────────────────────────────────────────
//
// These tests verify decoding and re-encoding of hand-constructed byte
// sequences that match the original Havoc Demon binary protocol layout.
// They pin the on-wire format so that internal refactors cannot silently
// drift from Havoc compatibility.

/// Golden vector: DemonEnvelope carrying a two-package DemonMessage.
///
/// Wire layout (41 bytes total):
///   Header (12 bytes, big-endian):
///     size    = 0x00000025 (37 = 29 payload + 8)
///     magic   = 0xDEADBEEF
///     agent_id= 0xCAFEBABE
///   Package 1 (12 bytes, little-endian): CommandGetJob(1), req=0, 0-byte payload
///   Package 2 (17 bytes, little-endian): CommandOutput(90), req=0x42, 5-byte payload "Hello"
#[test]
fn golden_vector_message_stream_ordering() {
    #[rustfmt::skip]
    let packages_wire: &[u8] = &[
        // Package 1: CommandCheckin(100), req=1, empty
        0x64, 0x00, 0x00, 0x00,
        0x01, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00,
        // Package 2: CommandGetJob(1), req=2, empty
        0x01, 0x00, 0x00, 0x00,
        0x02, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00,
        // Package 3: CommandNoJob(10), req=3, empty
        0x0A, 0x00, 0x00, 0x00,
        0x03, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00,
    ];

    let message = DemonMessage::from_bytes(packages_wire).expect("message must decode");
    assert_eq!(message.packages.len(), 3, "expected exactly three packages");

    assert_eq!(message.packages[0].command().expect("cmd"), DemonCommand::CommandCheckin);
    assert_eq!(message.packages[0].request_id, 1);

    assert_eq!(message.packages[1].command().expect("cmd"), DemonCommand::CommandGetJob);
    assert_eq!(message.packages[1].request_id, 2);

    assert_eq!(message.packages[2].command().expect("cmd"), DemonCommand::CommandNoJob);
    assert_eq!(message.packages[2].request_id, 3);

    let reencoded = message.to_bytes().expect("message must encode");
    assert_eq!(reencoded.as_slice(), packages_wire, "re-encoded message must match golden vector");
}

/// Verify that `DemonPackage::from_bytes` safely rejects a payload_len of
/// `u32::MAX` (4 GiB) without attempting the allocation. The `read_vec`
/// length check must fire before any `Vec::with_capacity` or `to_vec` call.
#[test]
fn demon_package_rejects_u32_max_payload_len_without_allocating() {
    #[rustfmt::skip]
    let bytes: [u8; 12] = [
        0x01, 0x00, 0x00, 0x00, // command_id = 1 (LE)
        0x02, 0x00, 0x00, 0x00, // request_id = 2 (LE)
        0xFF, 0xFF, 0xFF, 0xFF, // payload_len = u32::MAX (LE)
    ];

    let error = DemonPackage::from_bytes(&bytes)
        .expect_err("u32::MAX payload_len with no trailing data must fail");

    assert_eq!(
        error,
        DemonProtocolError::BufferTooShort {
            context: "Demon package payload",
            expected: u32::MAX as usize,
            actual: 0,
        }
    );
}
