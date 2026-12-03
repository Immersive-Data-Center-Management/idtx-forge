//! Fixtures encoded independently with Core's authoritative schemas:
//! `protoc -I ../idtx-core/shared/proto_messages --encode=idtxcore.BaseMessage base.proto`.
//! They keep protocol checks independent of the hand-maintained Rust field tags
//! and require neither protoc nor a sibling checkout when running the tests.

use idtx_collab::proto::{self, BaseMessage, base_message::Payload};
use prost::Message as _;

// Every fixture carries request_id=7, server_seq=8, membership="mine", epoch="epoch".
const HANDSHAKE: &[u8] = b"\x12\x8b\x01\x0a\x07session\x12\x05layer\x1a\x0ascene.usda\x22\x1b/api/v1/download/scene.usda*\x15collaborative_runtime2\x0bembedded-v1:\x04mineB\x05epochJ\x08revisionR\x0bapi-schemasR\x08receipts@\x07H\x08\x9a\x01\x04mine\xa2\x01\x05epoch";
const SNAPSHOT_COMPLETE: &[u8] =
    b":\x13\x0a\x05epoch\x12\x08revision\x18*@\x07H\x08\x9a\x01\x04mine\xa2\x01\x05epoch";
const CREATE_REQUEST: &[u8] = b"@\x07H\x08R/\x0a\x07session\x12\x06/World\x18\x01B\x1a\x0a\x04size\x12\x06double\x1a\x0a\x0a\x08\x00\x00\x00\x00\x00\x00\x04@\x9a\x01\x04mine\xa2\x01\x05epoch";
const CREATE_BROADCAST: &[u8] = b"@\x07H\x08Z5\x0a\x06/World\x12\x04Cube\x18\x01!\x00\x00\x00\x00\x00\x00\x04@r\x1a\x0a\x04size\x12\x06double\x1a\x0a\x0a\x08\x00\x00\x00\x00\x00\x00\x04@\x9a\x01\x04mine\xa2\x01\x05epoch";
const API_SCHEMA_REQUEST: &[u8] = b"@\x07H\x08\x9a\x01\x04mine\xa2\x01\x05epoch\xb2\x011\x0a\x07session\x12\x0c/World/Asset\x1a\x18\x08\x04\x12\x14IdtxCollisionBodyAPI";
const API_SCHEMA_BROADCAST: &[u8] = b"@\x07H\x08\x9a\x01\x04mine\xa2\x01\x05epoch\xba\x01*\x0a\x0c/World/Asset\x12\x18\x08\x04\x12\x14IdtxCollisionBodyAPI\x18\x01";
const API_SCHEMA_ACK: &[u8] = b"@\x07H\x08\x9a\x01\x04mine\xa2\x01\x05epoch\xc2\x018\x0a\x0c/World/Asset\x12\x22\x0a\x0aUnknownAPI\x10\x04\x1a\x0eunknown schema \x01(\x00\x12\x04\x10\x08 \x02";
const MUTATION_RECEIPT: &[u8] = b"@\x07H\x08\x9a\x01\x04mine\xa2\x01\x05epoch\xaa\x01\x1b\x0a\x08*\x02\x10\x01@\x07H\x03\x0a\x06j\x02\x10\x01H\x03\x12\x07applied";

fn assert_core_frame(bytes: &[u8], payload: Payload) {
    assert_eq!(
        BaseMessage::decode(bytes).unwrap(),
        BaseMessage {
            payload: Some(payload),
            request_id: 7,
            server_seq: 8,
            origin_membership_id: "mine".into(),
            epoch: "epoch".into(),
            ..Default::default()
        }
    );
}

#[test]
fn core_handshake_and_snapshot_preserve_embedded_metadata() {
    assert_core_frame(
        HANDSHAKE,
        Payload::Handshake(proto::Handshake {
            session_id: "session".into(),
            session_layer: "layer".into(),
            usd_path: "scene.usda".into(),
            usd_uri: "/api/v1/download/scene.usda".into(),
            mode: "collaborative_runtime".into(),
            profile: "embedded-v1".into(),
            membership_id: "mine".into(),
            epoch: "epoch".into(),
            base_revision: "revision".into(),
            features: vec!["api-schemas".into(), "receipts".into()],
        }),
    );
    assert_core_frame(
        SNAPSHOT_COMPLETE,
        Payload::SnapshotComplete(proto::SnapshotComplete {
            epoch: "epoch".into(),
            base_revision: "revision".into(),
            durable_seq: 42,
        }),
    );

    // Older sessions omit the additive metadata and send an empty marker.
    assert_eq!(
        BaseMessage::decode(b"\x3a\x00".as_slice()).unwrap(),
        BaseMessage {
            payload: Some(Payload::SnapshotComplete(proto::SnapshotComplete::default())),
            ..Default::default()
        }
    );
}

#[test]
fn core_creation_messages_preserve_inline_attributes() {
    let attributes = vec![proto::PrimAttribute {
        name: "size".into(),
        type_name: "double".into(),
        value: Some(proto::AttributeValue {
            doubles: vec![2.5],
            ..Default::default()
        }),
    }];
    assert_core_frame(
        CREATE_REQUEST,
        Payload::CreatePrim(proto::CreatePrimRequest {
            session_id: "session".into(),
            parent_path: "/World".into(),
            r#type: proto::PrimType::Cube as i32,
            attributes: attributes.clone(),
            ..Default::default()
        }),
    );
    assert_core_frame(
        CREATE_BROADCAST,
        Payload::CreatePrimBroadcast(proto::CreatePrimBroadcast {
            parent_path: "/World".into(),
            prim_name: "Cube".into(),
            r#type: proto::PrimType::Cube as i32,
            size: Some(2.5),
            attributes,
            ..Default::default()
        }),
    );
}

#[test]
fn core_api_schema_payloads_coexist_with_membership_and_epoch() {
    let operations = vec![proto::ApiSchemaListOperation {
        r#type: proto::ApiSchemaListOpType::Appended as i32,
        schemas: vec!["IdtxCollisionBodyAPI".into()],
    }];
    assert_core_frame(
        API_SCHEMA_REQUEST,
        Payload::SetPrimApiSchemas(proto::SetPrimApiSchemasRequest {
            session_id: "session".into(),
            prim_path: "/World/Asset".into(),
            operations: operations.clone(),
        }),
    );
    assert_core_frame(
        API_SCHEMA_BROADCAST,
        Payload::SetPrimApiSchemasBroadcast(proto::SetPrimApiSchemasBroadcast {
            prim_path: "/World/Asset".into(),
            operations,
            replace: true,
        }),
    );
    assert_core_frame(
        API_SCHEMA_ACK,
        Payload::SetPrimApiSchemasAck(proto::SetPrimApiSchemasAck {
            prim_path: "/World/Asset".into(),
            failed: vec![
                proto::ApiSchemaError {
                    name: "UnknownAPI".into(),
                    reason: proto::ApiSchemaFailureReason::UnknownSchema as i32,
                    detail: "unknown schema".into(),
                    operation_index: 1,
                    schema_index: Some(0),
                },
                proto::ApiSchemaError {
                    reason: proto::ApiSchemaFailureReason::InvalidOperation as i32,
                    operation_index: 2,
                    ..Default::default()
                },
            ],
        }),
    );
}

#[test]
fn core_mutation_receipt_retains_historical_frames() {
    assert_core_frame(
        MUTATION_RECEIPT,
        Payload::MutationReceipt(proto::MutationReceipt {
            canonical_frames: vec![
                b"\x2a\x02\x10\x01\x40\x07\x48\x03".to_vec(),
                b"\x6a\x02\x10\x01\x48\x03".to_vec(),
            ],
            status: "applied".into(),
        }),
    );
}
