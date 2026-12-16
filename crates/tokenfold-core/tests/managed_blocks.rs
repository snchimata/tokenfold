use tokenfold_core::managed_blocks::{BlockKind, edit_block, read_block};

#[test]
fn managed_marker_blocks_escape_delimiters_and_undo_exact_bytes() {
    let original = "# Instructions\r\nKeep this verbatim, no final newline.";
    let body = "Keep k --> and <!-- here, even <!-- tokenfold:learn:end -->.\nLiteral &lt;!-- and &amp; also round-trip.\r";
    let installed = edit_block(original, BlockKind::Learn, None, Some(body)).unwrap();
    assert!(installed.starts_with(original));
    assert_eq!(installed.matches("<!--").count(), 2);
    assert_eq!(installed.matches("-->").count(), 2);
    assert_eq!(
        read_block(&installed, BlockKind::Learn).unwrap().as_deref(),
        Some(body)
    );
    assert_eq!(
        edit_block(&installed, BlockKind::Learn, Some(body), Some(body)).unwrap(),
        installed
    );
    assert_eq!(
        edit_block(&installed, BlockKind::Learn, Some(body), None).unwrap(),
        original
    );
}

#[test]
fn managed_marker_blocks_share_a_file_without_claiming_other_blocks() {
    let original = "first line\n";
    let learn = edit_block(original, BlockKind::Learn, None, Some("learned")).unwrap();
    let both = edit_block(&learn, BlockKind::Memory, None, Some("remembered\n\n")).unwrap();
    assert_eq!(
        read_block(&both, BlockKind::Learn).unwrap().as_deref(),
        Some("learned")
    );
    let unchanged_user_edits = both.replace("first line", "user-edited line");
    let only_memory = edit_block(
        &unchanged_user_edits,
        BlockKind::Learn,
        Some("learned"),
        None,
    )
    .unwrap();
    let only_user = edit_block(
        &only_memory,
        BlockKind::Memory,
        Some("remembered\n\n"),
        None,
    )
    .unwrap();
    assert_eq!(only_user, "user-edited line\n");
    assert!(edit_block(&both, BlockKind::Learn, None, Some("foreign attempt")).is_err());
    assert!(
        edit_block(
            &both.replace("remembered", "changed"),
            BlockKind::Memory,
            Some("remembered\n\n"),
            None
        )
        .is_err()
    );
}

#[test]
fn managed_marker_blocks_refuse_unbalanced_mismatched_or_duplicate_markers() {
    let okay = edit_block("outside", BlockKind::Learn, None, Some("learned")).unwrap();
    for invalid in [
        "outside\n<!-- tokenfold:learn:start -->\n".into(),
        "outside\n<!-- tokenfold:learn:end -->\n".into(),
        okay.replace("tokenfold:learn:end", "tokenfold:memory:end"),
        okay.replace("learned", "<!-- tokenfold:memory:start -->\nlearned"),
        okay.replace("learned", "unsanitized -->"),
        format!("{okay}{okay}"),
    ] {
        assert!(
            read_block(&invalid, BlockKind::Memory).is_err(),
            "{invalid:?}"
        );
        assert!(edit_block(&invalid, BlockKind::Memory, None, Some("replacement")).is_err());
    }
}

#[test]
fn managed_marker_blocks_keep_empty_documents_and_bare_carriage_returns() {
    for original in ["", "line\r", "line\r\n", "line\n\n"] {
        for payload in ["", "<!-->", "&lt;!--&gt;", "literal\r", "\r\ntext\n"] {
            let installed = edit_block(original, BlockKind::Memory, None, Some(payload)).unwrap();
            assert_eq!(
                read_block(&installed, BlockKind::Memory)
                    .unwrap()
                    .as_deref(),
                Some(payload)
            );
            assert_eq!(
                edit_block(&installed, BlockKind::Memory, Some(payload), None).unwrap(),
                original
            );
        }
    }
}
