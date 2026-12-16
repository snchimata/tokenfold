# tokenfold-image

Use `strip_metadata` on JPEG or PNG bytes to remove supported metadata
without recompressing pixel data. Removed metadata cannot be recovered from
the output. Keep the original if you need it.

Downscaling changes pixels and requires the optional `image-resize` feature.
OCR and image summarization are not implemented.

`cargo add tokenfold-image`

[Tokenfold](https://github.com/snchimata/tokenfold) | [Documentation](https://github.com/snchimata/tokenfold/blob/main/docs/agent-handbook.md)
