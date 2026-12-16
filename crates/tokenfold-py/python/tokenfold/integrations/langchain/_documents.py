"""Explicit BM25 selection over a caller-supplied sequence of LangChain documents."""

from collections.abc import Callable, Sequence
from typing import Literal, TypedDict

from langchain_core.callbacks import Callbacks
from langchain_core.documents import Document
from langchain_core.documents.compressor import BaseDocumentCompressor
from pydantic import Field

from ... import _native


class DocumentReceipt(TypedDict):
    strategy: Literal["bm25", "passthrough"]
    kept: list[int]
    dropped: list[int]


class TokenfoldDocumentCompressor(BaseDocumentCompressor):
    """Keep every document by default. Setting top_k opts into lossy selection.

    The receipt uses zero-based input positions, not document IDs. Selected
    documents retain their identity and are returned in descending score order.
    """

    top_k: int | None = Field(default=None, strict=True, gt=0, frozen=True)
    on_receipt: Callable[[DocumentReceipt], None] | None = Field(default=None, exclude=True, repr=False)

    def compress_documents_with_receipt(
        self, documents: Sequence[Document], query: str
    ) -> tuple[list[Document], DocumentReceipt]:
        docs = list(documents)
        if self.top_k is None or self.top_k >= len(docs) or not query.strip():
            return docs, {"strategy": "passthrough", "kept": list(range(len(docs))), "dropped": []}

        kept = _native._bm25_indices([doc.page_content for doc in docs], query, self.top_k)
        selected = set(kept)
        return [docs[i] for i in kept], {
            "strategy": "bm25",
            "kept": kept,
            "dropped": [i for i in range(len(docs)) if i not in selected],
        }

    def compress_documents(
        self, documents: Sequence[Document], query: str, callbacks: Callbacks | None = None
    ) -> list[Document]:
        result, receipt = self.compress_documents_with_receipt(documents, query)
        if self.on_receipt is not None:
            self.on_receipt(receipt)
        return result
