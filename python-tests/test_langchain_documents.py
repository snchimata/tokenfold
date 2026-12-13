"""Installed LangChain document selection contract. No external retriever or model."""

import asyncio

import pytest

pytest.importorskip("langchain_core")
from langchain_core.documents import Document
from langchain_core.documents.compressor import BaseDocumentCompressor
from tokenfold.integrations.langchain import TokenfoldDocumentCompressor


def documents():
    return [
        Document(page_content=text, id="duplicate", metadata={"private": {"index": i}})
        for i, text in enumerate(["water", "coffee", "coffee", "tea"])
    ]


def test_document_selection_is_opt_in_preserves_objects_and_reports_only_indices():
    docs = documents()
    before = [doc.model_dump() for doc in docs]
    for options, query in [({}, "coffee"), ({"top_k": 2}, "  "), ({"top_k": 4}, "coffee")]:
        compressor = TokenfoldDocumentCompressor(**options)
        result, receipt = compressor.compress_documents_with_receipt(docs, query)
        assert result == docs
        assert receipt == {"strategy": "passthrough", "kept": [0, 1, 2, 3], "dropped": []}

    receipts = []
    compressor = TokenfoldDocumentCompressor(top_k=2, on_receipt=receipts.append)
    assert isinstance(compressor, BaseDocumentCompressor)
    result = compressor.compress_documents(docs, "coffee", callbacks=None)
    assert len(result) == 2 and result[0] is docs[1] and result[1] is docs[2]
    assert receipts == [{"strategy": "bm25", "kept": [1, 2], "dropped": [0, 3]}]
    assert asyncio.run(compressor.acompress_documents(docs, "tea"))[0] is docs[3]
    assert receipts[-1] == {"strategy": "bm25", "kept": [3, 0], "dropped": [1, 2]}
    assert before == [doc.model_dump() for doc in docs]


@pytest.mark.parametrize("top_k", [0, -1, True, 1.5, "1"])
def test_document_selection_rejects_invalid_limits(top_k):
    with pytest.raises(ValueError):
        TokenfoldDocumentCompressor(top_k=top_k)


def test_document_selection_does_not_echo_or_report_secret_input():
    receipts = []
    compressor = TokenfoldDocumentCompressor(top_k=1, on_receipt=receipts.append)
    secret = "sk-" + "TESTONLY0123456789abcdefghijkl"
    docs = documents()
    for query, text in [(secret, "tea"), ("tea", secret)]:
        docs[0].page_content = text
        with pytest.raises(ValueError) as exc:
            compressor.compress_documents(docs, query)
        assert secret not in str(exc.value)
    assert not receipts
