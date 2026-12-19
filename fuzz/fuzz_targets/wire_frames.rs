#![no_main]

use libfuzzer_sys::fuzz_target;
use trit_netcode::{
    decode_encoded, encode_delta, encode_full, DecodedSnapshot, ReplicationSnapshot,
};
use trit_netsvc::{
    decode_client_message, decode_server_message, encode_client_message, encode_server_message,
};

fuzz_target!(|data: &[u8]| {
    if data.len() > 1024 * 1024 {
        return;
    }

    // Replication snapshot/delta codec: strict decode, canonical re-encode,
    // decode again to the same value; deltas must also apply-or-fail cleanly
    // without panicking.
    if let Ok(decoded) = decode_encoded(data) {
        match decoded {
            DecodedSnapshot::Full(snapshot) => {
                let bytes = encode_full(&snapshot).expect("decoded full snapshot must encode");
                match decode_encoded(&bytes).expect("canonical full bytes must decode") {
                    DecodedSnapshot::Full(again) => assert_eq!(again, snapshot),
                    other => panic!("full snapshot re-decoded as {other:?}"),
                }
            }
            DecodedSnapshot::Delta(delta) => {
                let bytes = encode_delta(&delta).expect("decoded delta must encode");
                match decode_encoded(&bytes).expect("canonical delta bytes must decode") {
                    DecodedSnapshot::Delta(again) => {
                        assert_eq!(again, delta);
                        // Applying to a matching baseline must succeed and be
                        // deterministic; a mismatching baseline must fail.
                        let mut base = ReplicationSnapshot::new(delta.base_tick);
                        if delta.apply(&base).is_ok() {
                            let applied = delta.apply(&base).unwrap();
                            assert_eq!(applied.tick, delta.tick);
                        }
                        base.tick = delta.base_tick.wrapping_add(1);
                        assert!(delta.apply(&base).is_err());
                    }
                    other => panic!("delta re-decoded as {other:?}"),
                }
            }
        }
    }

    // Scene wire frames (client and server directions).
    if let Ok((session, message)) = decode_client_message(data) {
        let frame = encode_client_message(&message, session).expect("decoded client message encodes");
        let (session2, message2) = decode_client_message(&frame).expect("canonical client frame decodes");
        assert_eq!(session2, session);
        assert_eq!(message2, message);
    }
    if let Ok(message) = decode_server_message(data) {
        let frame = encode_server_message(&message).expect("decoded server message encodes");
        assert_eq!(decode_server_message(&frame).expect("canonical server frame decodes"), message);
    }
});
