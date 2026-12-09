//! Multi-zone journal isolation and replay.

use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use trit_kernel::ZoneId;
use trit_store::{JournalOptions, JournalReader, JournalStore, Lsn, SegmentJournal, SyncPolicy};

fn options() -> JournalOptions {
    JournalOptions {
        segment_bytes: 64 * 1024,
        max_record_bytes: 4096,
    }
}

fn temp_root(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_nanos();
    std::env::temp_dir().join(format!(
        "trit-store-multi-zone-{}-{label}-{stamp}",
        std::process::id()
    ))
}

#[test]
fn multi_zone_journals_keep_independent_lsn_and_records() {
    let root = temp_root("isolation");
    fs::create_dir_all(&root).expect("create root");

    let zone_a = ZoneId::new(101);
    let zone_b = ZoneId::new(102);

    {
        let mut journal_a = SegmentJournal::open(&root, zone_a, options()).expect("open a");
        let mut journal_b = SegmentJournal::open(&root, zone_b, options()).expect("open b");

        journal_a
            .append(b"a-1", SyncPolicy::Buffered)
            .expect("append a1");
        journal_b
            .append_batch(&[b"b-1", b"b-2"], SyncPolicy::Buffered)
            .expect("append b1/b2");
        journal_a
            .append_batch(&[b"a-2", b"a-3"], SyncPolicy::Buffered)
            .expect("append a2/a3");

        assert_eq!(journal_a.latest_lsn(), Lsn::new(3));
        assert_eq!(journal_b.latest_lsn(), Lsn::new(2));
    }

    // Both shared readers may coexist and replay their own zone only.
    let reader_a = JournalReader::open(&root, zone_a, options()).expect("reader a");
    let reader_b = JournalReader::open(&root, zone_b, options()).expect("reader b");

    let records_a = reader_a.replay(Lsn::ZERO).expect("replay a");
    let records_b = reader_b.replay(Lsn::ZERO).expect("replay b");

    assert_eq!(records_a.len(), 3);
    assert_eq!(records_b.len(), 2);
    assert_eq!(
        records_a
            .iter()
            .map(|record| record.payload.as_slice())
            .collect::<Vec<_>>(),
        vec![b"a-1".as_slice(), b"a-2".as_slice(), b"a-3".as_slice()]
    );
    assert_eq!(
        records_b
            .iter()
            .map(|record| record.payload.as_slice())
            .collect::<Vec<_>>(),
        vec![b"b-1".as_slice(), b"b-2".as_slice()]
    );
    assert!(records_a.iter().all(|record| record.zone == zone_a));
    assert!(records_b.iter().all(|record| record.zone == zone_b));

    assert_eq!(
        records_a
            .iter()
            .map(|record| record.lsn)
            .collect::<Vec<_>>(),
        vec![Lsn::new(1), Lsn::new(2), Lsn::new(3)]
    );
    assert_eq!(
        records_b
            .iter()
            .map(|record| record.lsn)
            .collect::<Vec<_>>(),
        vec![Lsn::new(1), Lsn::new(2)]
    );

    drop(reader_a);
    drop(reader_b);
    fs::remove_dir_all(&root).expect("remove root");
}
