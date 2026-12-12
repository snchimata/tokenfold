use tokenfold_core::relevance::{Bm25Index, Chunk};

#[test]
fn core_ranking_and_legacy_rag_types_are_the_same() {
    let corpus: Vec<tokenfold_rag::Chunk> = vec![
        Chunk {
            id: "first".into(),
            text: "  Café, receipts!\r\n".into(),
        },
        Chunk {
            id: "second".into(),
            text: "Café receipts".into(),
        },
        Chunk {
            id: "irrelevant".into(),
            text: "records budget".into(),
        },
    ];
    let index: tokenfold_rag::Bm25Index = Bm25Index::build(&corpus);
    let hits: Vec<tokenfold_rag::RetrievedChunk> = index.retrieve("CAFÉ receipts", 2);
    assert_eq!(
        hits.iter().map(|hit| hit.id.as_str()).collect::<Vec<_>>(),
        ["first", "second"]
    );
    assert_eq!(hits[0].score, hits[1].score);
    assert!(hits[0].score > 0.0);
    assert_eq!(hits[0].text.as_bytes(), corpus[0].text.as_bytes());
}
