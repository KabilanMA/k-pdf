#!/bin/sh
# Downloads text-recognition (OCR) models k-pdf uses to find words in images
# (see src/ocr/), verified against known SHA-256 sums.
#
#   packaging/fetch-ocr-models.sh                         # ocrs (default) into user data folder
#   packaging/fetch-ocr-models.sh DIR                     # ocrs into DIR (used for packages)
#   packaging/fetch-ocr-models.sh --model pp-ocrv6-tiny   # PP-OCRv6 Mobile (Tiny, 49 languages)
#   packaging/fetch-ocr-models.sh --model pp-ocrv6-small  # PP-OCRv6 Mobile (Small, 50 languages)
set -eu

MODEL="ocrs"
if [ "${1:-}" = "--model" ]; then
    MODEL="${2:-}"
    shift 2
fi

if [ $# -ge 1 ]; then
    DIR="$1"
elif [ "$(uname)" = "Darwin" ]; then
    DIR="$HOME/Library/Application Support/k-pdf/models"
else
    DIR="${XDG_DATA_HOME:-$HOME/.local/share}/k-pdf/models"
fi
mkdir -p "$DIR"

sha256() {
    if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1; else shasum -a 256 "$1" | cut -d' ' -f1; fi
}

fetch() {
    url="$1"; name="$2"; sum="$3"
    if [ -f "$DIR/$name" ] && [ "$(sha256 "$DIR/$name")" = "$sum" ]; then
        echo "$DIR/$name is up to date"
        return
    fi
    curl -fsSL "$url" -o "$DIR/$name.part"
    if [ "$(sha256 "$DIR/$name.part")" != "$sum" ]; then
        rm -f "$DIR/$name.part"
        echo "error: $name doesn't match its known checksum" >&2
        exit 1
    fi
    mv "$DIR/$name.part" "$DIR/$name"
    echo "downloaded $DIR/$name"
}

case "$MODEL" in
    ocrs)
        BASE="https://ocrs-models.s3-accelerate.amazonaws.com"
        fetch "$BASE/text-detection.onnx" text-detection.onnx "a917b23dbd9524b465df7e922641b3ff2981623df4ded5a0234004ef2fee7cfe"
        fetch "$BASE/text-recognition.onnx" text-recognition.onnx "86c145c2edb96c8caed5b1ebb8f44d706408922211451c309c625157dd6061c5"
        ;;
    pp-ocrv6-tiny)
        BASE="https://huggingface.co/m92/rapidocr-pp-ocrv6-tiny-onnx/resolve/main"
        fetch "$BASE/PP-OCRv6_det_tiny.onnx" PP-OCRv6_det_tiny.onnx "f42c0fbd294d95eac1a550e131b277dac97462c8025fa4b6c3cec1b7894bd3d5"
        fetch "$BASE/PP-OCRv6_rec_tiny.onnx" PP-OCRv6_rec_tiny.onnx "e16e242de5937ad92609223f19bc2aff3727ee40b095f996907c24749bad251b"
        ;;
    pp-ocrv6-small)
        BASE="https://huggingface.co/m92/rapidocr-pp-ocrv6-small-onnx/resolve/main"
        fetch "$BASE/PP-OCRv6_det_small.onnx" PP-OCRv6_det_small.onnx "090f04abcd9d9a7498bc4ebf677e4cb9bdce1fe4197ddb7e529f1ef44e1ff94f"
        fetch "$BASE/PP-OCRv6_rec_small.onnx" PP-OCRv6_rec_small.onnx "6f327246b50388f3c176ae304bd95767ea6dc0c9ae92153ef8cbe210b3c14884"
        ;;
    *)
        echo "error: unknown model '$MODEL' (choose ocrs, pp-ocrv6-tiny, or pp-ocrv6-small)" >&2
        exit 1
        ;;
esac
