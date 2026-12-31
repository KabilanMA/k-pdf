#!/bin/sh
# Downloads text-recognition (OCR) models k-pdf uses to find words in images
# (see src/ocr/), verified against known SHA-256 sums.
#
#   packaging/fetch-ocr-models.sh                         # ocrs (default) into user data folder
#   packaging/fetch-ocr-models.sh DIR                     # ocrs into DIR (used for packages)
#   packaging/fetch-ocr-models.sh --model pp-ocrv6-tiny   # PP-OCRv6 Mobile (Tiny, Chinese & Latin)
#   packaging/fetch-ocr-models.sh --model pp-ocrv6-small  # PP-OCRv6 Mobile (Small, Chinese, Japanese & Latin)
#   packaging/fetch-ocr-models.sh --model pp-ocr-korean   # PP-OCRv5 Mobile (Korean & English)
#   packaging/fetch-ocr-models.sh --model pp-ocr-arabic   # PP-OCRv3 Mobile (Arabic, Persian & Urdu — RTL)
#   packaging/fetch-ocr-models.sh --model pp-ocr-cyrillic # PP-OCRv5 Mobile (Russian, Ukrainian, Belarusian, Bulgarian)
#   packaging/fetch-ocr-models.sh --model pp-ocr-devanagari # PP-OCRv3 Mobile (Hindi, Marathi, Nepali, Sanskrit)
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
    pp-ocr-korean)
        DET="https://huggingface.co/m92/rapidocr-pp-ocrv6-small-onnx/resolve/main"
        BASE="https://huggingface.co/monkt/paddleocr-onnx/resolve/main/languages/korean"
        fetch "$DET/PP-OCRv6_det_small.onnx" PP-OCRv6_det_small.onnx "090f04abcd9d9a7498bc4ebf677e4cb9bdce1fe4197ddb7e529f1ef44e1ff94f"
        fetch "$BASE/rec.onnx" PP-OCRv5_rec_korean.onnx "322f140154c820fcb83c3d24cfe42c9ec70dd1a1834163306a7338136e4f1eaa"
        fetch "$BASE/dict.txt" PP-OCRv5_dict_korean.txt "a88071c68c01707489baa79ebe0405b7beb5cca229f4fc94cc3ef992328802d7"
        ;;
    pp-ocr-arabic)
        DET="https://huggingface.co/m92/rapidocr-pp-ocrv6-small-onnx/resolve/main"
        BASE="https://huggingface.co/monkt/paddleocr-onnx/resolve/main/languages/arabic"
        fetch "$DET/PP-OCRv6_det_small.onnx" PP-OCRv6_det_small.onnx "090f04abcd9d9a7498bc4ebf677e4cb9bdce1fe4197ddb7e529f1ef44e1ff94f"
        fetch "$BASE/rec.onnx" PP-OCRv3_rec_arabic.onnx "7982d371612785238fd99080cff36354deaec84fdc6ff7da9c82af4243fa0c9a"
        fetch "$BASE/dict.txt" PP-OCRv3_dict_arabic.txt "637c27c88512c22089bef927b34ada08f748dc132ac70facd68d8202384c2726"
        ;;
    pp-ocr-cyrillic)
        DET="https://huggingface.co/m92/rapidocr-pp-ocrv6-small-onnx/resolve/main"
        BASE="https://huggingface.co/monkt/paddleocr-onnx/resolve/main/languages/eslav"
        fetch "$DET/PP-OCRv6_det_small.onnx" PP-OCRv6_det_small.onnx "090f04abcd9d9a7498bc4ebf677e4cb9bdce1fe4197ddb7e529f1ef44e1ff94f"
        fetch "$BASE/rec.onnx" PP-OCRv5_rec_eslav.onnx "dc6bf0e855247decce214ba6dae5bc135fa0ad725a5918a7fcfb59fad6c9cdee"
        fetch "$BASE/dict.txt" PP-OCRv5_dict_eslav.txt "3e95f1581557162870cacdba5af91a4c6be2890710d395b0c3c7578e7ee5e6eb"
        ;;
    pp-ocr-devanagari)
        DET="https://huggingface.co/m92/rapidocr-pp-ocrv6-small-onnx/resolve/main"
        BASE="https://huggingface.co/monkt/paddleocr-onnx/resolve/main/languages/hindi"
        fetch "$DET/PP-OCRv6_det_small.onnx" PP-OCRv6_det_small.onnx "090f04abcd9d9a7498bc4ebf677e4cb9bdce1fe4197ddb7e529f1ef44e1ff94f"
        fetch "$BASE/rec.onnx" PP-OCRv3_rec_hindi.onnx "43df175fa3c877fbf7bcc4e5bd1e203e24ec450cd3ea96c9e802c86e39a4d4cf"
        fetch "$BASE/dict.txt" PP-OCRv3_dict_hindi.txt "b5f1be6d8bbff1a19fb96c5d4ca96a423380234bb7d2ce0e07b5838adb4d18ea"
        ;;
    *)
        echo "error: unknown model '$MODEL' (choose ocrs, pp-ocrv6-tiny, pp-ocrv6-small, pp-ocr-korean, pp-ocr-arabic, pp-ocr-cyrillic, or pp-ocr-devanagari)" >&2
        exit 1
        ;;
esac
