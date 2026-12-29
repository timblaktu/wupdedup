# Similarity ("looks the same") options for wupdedup (2026-12-29)

Decision input for the review-only similarity stage that [direction decision D5](direction-decision-2026.md#d5-perceptual-or-embedding-similarity-now-or-later) deferred until after D1-D4. It deepens and in places corrects [ecosystem survey area 4](ecosystem-survey-2026.md#area-4-near-duplicate--similarity-detection-in-rust-state-as-of-2026-12-28). All versions, dates and download counts were checked against crates.io, PyPI, the GitHub API and upstream source on 2026-12-28/29. Estimates are marked **(est.)**, unchecked claims **(unverified)**.

Local clones used for source-level checks (all `--depth 1`, in `~/src`): `czkawka` (HEAD 76b4c3e, 2026-12-28, unreleased 13.0), `similario`, `img_hash` (the `image_hasher` crate), `nom-exif`, `osxphotos`, `ThreatExchange` (sparse: pdq, tmk, vpdq, hashing).

Glossary used throughout:

- **Exact duplicate**: byte-identical file (same BLAKE3). Already handled by wupdedup.
- **Near-duplicate**: the same photo after a resize, re-encode, metadata strip, small crop, filter or watermark (for example the WhatsApp copy of a camera original).
- **Same moment**: different files from one capture event: a Live Photo still and its video, burst frames, a RAW and its JPEG, a HEIC and its converted JPEG, a Google "-edited" copy.
- **Semantic similarity**: different photos of the same kind of thing (two sunsets). Never a dedup candidate.
- **Perceptual hash**: a 64-256 bit fingerprint of how an image looks; two images are compared by **Hamming distance** (number of differing bits).
- **Embedding**: a vector (384-1024 numbers) produced by a neural network; compared by cosine distance.
- **pHash / dHash / aHash / wHash**: DCT-based, gradient-based, mean-based and wavelet-based hashes. **PDQ**: Meta's 256-bit DCT hash with a quality score. **DCT**: discrete cosine transform.
- **ONNX**: a portable neural-network file format; **ONNX Runtime (ORT)**: Microsoft's C++ engine that runs it.
- **ANN / HNSW**: approximate nearest-neighbour search / its most common graph index. **BK-tree**: a tree for Hamming-radius search. **MIH**: multi-index hashing, which splits a hash into chunks and looks each chunk up exactly.
- **Precision**: share of proposed pairs that are real duplicates. **Recall**: share of real duplicates that get proposed.

---

## 1. The problem in plain language

After exact dedup, a typical cross-cloud library still holds copies that are the same picture but not the same bytes. A concrete example from the kind of data wupdedup indexes:

| File | Source | Bytes | What it is | Exact match? | What should happen |
|---|---|---|---|---|---|
| `IMG_4512.HEIC` 4032x3024, 2.9 MB | local iPhone export | A | camera original | - | keep |
| `IMG_4512.JPG` 4032x3024, 3.6 MB | iCloud "Most Compatible" download | B | same capture, converted | no | "same moment" pair |
| `IMG_4512.MOV` 3 s | iCloud | C | Live Photo video | no | attach to the still, never a duplicate |
| `IMG_4512.jpg` 2048x1536, 610 KB | SmugMug "Large" | D | resized re-encode | no | near-duplicate, review |
| `IMG_4512-edited.jpg` | Google Takeout | E | cropped 5% and brightened | no | near-duplicate, review |
| `IMG_4513.HEIC` | local | F | next burst frame, 0.3 s later | no | "same moment" burst, review |
| `IMG_9001.HEIC` | local | G | different sunset, same beach | no | must NOT be proposed |

Exact hashing groups none of A-F. A cheap perceptual hash groups A, B and D reliably, E sometimes, and F unpredictably. A semantic model (CLIP, which Immich uses) may group G with A. Metadata alone links A, B, C and F with certainty. So "similarity" is really three different jobs with different right tools, and the stage has to tell the owner which kind of match each proposal is, because the plan file is reviewed by a human and nothing here is ever auto-deleted.

What changed since the January 2023 prior-art survey on `main`:

- Learned copy-detection models now clearly beat hashes on crops (a 2026 benchmark puts PDQ at 0% and DINOv2-S at 91% Recall@1 for a 70% centre crop), and Immich, Ente and AntiDupl all moved to embeddings.
- Running those models from Rust became practical (`ort` 2.0 RC, `candle`, pure-Rust `rten`), and nixpkgs now ships ONNX Runtime 1.32 and libheif 1.23.7.
- The maintained hash crate is `image_hasher` 4.x (czkawka's author), which changed hash values in 3.0; `img_hash` is dead.
- HEIC can be decoded in pure Rust (young), and `nom-exif` reads HEIC, MOV and Motion Photo metadata.
- SQLite (chosen in D1) now has `sqlite-vec` with Hamming and float search inside the database file.

## 2. Recommendation (1-2 sentences)

Build it in wupdedup, staged: **stage 0** links "same moment" files from metadata, **stage 1** compares a 64-bit pHash (`image_hasher` 4.x on orientation-corrected pixels, stored in SQLite and searched with plain-SQL multi-index hashing), and an opt-in **stage 2** confirms or extends candidates with a small Apache-licensed embedding model (DINOv2 ViT-S/14, 23 MiB int8 ONNX). Every result lands in a separate `review` section of the plan file that `apply` never executes. Use czkawka's algorithm as the blueprint (MIT, copy with attribution), not its library, and treat `czkawka_cli` and Immich as optional second opinions.

## 3. The pieces, compared

### 3.1 Classical perceptual hashes

How robust each hash is, in measured numbers. Values are mean normalized Hamming distance from original to modified copy, with approximate bits in brackets (McKeown and Buchanan, DFRWS EU 2023, 1M Flickr images, [arXiv 2212.08035](https://arxiv.org/abs/2212.08035), Table 5). pHash and wHash are 64-bit; PDQ and Blockhash 256-bit.

| Modification | pHash-64 | wHash-64 | PDQ-256 | Blockhash-256 |
|---|---|---|---|---|
| JPEG quality 30 | 0.005 (~0.3) | 0.003 (~0.2) | 0.009 (~2.4) | 0.010 (~2.4) |
| 96 px thumbnail | 0.025 (~1.6) | 0.016 (~1) | 0.072 (~18) | 0.025 (~6.5) |
| Corner watermark | 0.123 (~8) | 0.045 (~3) | 0.103 (~26) | 0.050 (~13) |
| Crop 5% each side | 0.169 (~11) | 0.105 (~7) | 0.326 (~83) | 0.167 (~43) |
| 30 px border added | 0.266 (~17) | 0.274 (~17.5) | 0.395 (~101) | 0.278 (~71) |
| Mirror | 0.490 (random) | 0.347 | 0.498 (random) | 0.445 |

Qualitative summary:

| Edit | aHash | dHash | pHash | wHash | PDQ |
|---|---|---|---|---|---|
| Resize, re-encode, format change, metadata strip | good | good | very good | very good | very good |
| Heavy JPEG (q15-30) | ok | ok | good | good | good (1-5 cluster splits of 157 at q30-q15, [hashing.pdf](https://github.com/meta/ThreatExchange/blob/main/hashing/hashing.pdf)) |
| Small crop (5%) | poor | poor | borderline | ok | fails |
| Larger crop | fails | fails | fails | fails | fails ("out of scope", hashing.pdf) |
| 90/180/270 rotation, flip | fails unless the 8 orientations are hashed | same | same | same | cheap 8-way "dihedral" hashes |
| Free rotation | fails | fails | fails | fails | fails |

False positives (unrelated images that match), the number that matters for a review queue:

- Jain, Cretu, de Montjoye, USENIX Security 2022 ([arXiv 2106.09820](https://arxiv.org/abs/2106.09820)): with a 500k-image database and the tightest thresholds, the chance that an unrelated image matches something is 0.17% for pHash (distance 6), 0.16% dHash (4), 0.11% PDQ (70), 6.44% aHash (3). At loose thresholds it climbs to 15-73%. A personal library is full of genuinely similar shots, so real rates are higher. This alone justifies review-only.
- Meta: random PDQ pairs sit about 128 bits apart (range 90-160); match at 31 or less, discard images with quality 49 or less ([pdq README](https://github.com/meta/ThreatExchange/blob/main/pdq/README.md)).
- idealo imagededup benchmark ([docs](https://idealo.github.io/imagededup/user_guide/benchmarks/)): on a set dominated by flips, crops and 25-degree rotations, 64-bit pHash at distance 10 gets precision 0.34 / recall 0.08. That set is the worst case for global hashes; resize/re-encode copies fare far better.

Typical thresholds: 64-bit pHash 0 = same, about 5 = probably the same, 10 or more = probably different ([hackerfactor](https://www.hackerfactor.com/blog/index.php?/archives/432-Looks-Like-It.html)); imagededup default 10; czkawka presets for 64 bits are VeryHigh 1, High 2, Medium 5, Small 7 (`czkawka_core/src/tools/similar_images/mod.rs:25-30`); PDQ near-duplicate 3, close 8, match 31 ([python-threatexchange](https://github.com/meta/ThreatExchange/blob/main/python-threatexchange/threatexchange/signal_type/pdq/signal.py)).

Hashes that are not options:

- **Apple NeuralHash**: proprietary weights extracted from iOS with no licence to redistribute; collisions were public within days in August 2021 ([AppleNeuralHash2ONNX #1](https://github.com/AsuharietYgvar/AppleNeuralHash2ONNX/issues/1)); Apple dropped CSAM scanning on 2022-12-07 ([MacRumors](https://www.macrumors.com/2022/12/07/apple-abandons-icloud-csam-detection/)).
- **Microsoft PhotoDNA**: closed, licensed only to vetted organizations for child-safety use ([FAQ](https://www.microsoft.com/en-us/photodna/faq)).
- **ISCC image code** (ISO 24138:2024, Rust `iscc-lib` 0.8.0, 2026-11-23): essentially a 64-bit pHash with standard preprocessing. Interesting as an interchange ID, not better at matching. WATCH.
- **C2PA soft bindings / TrustMark**: watermarks must be embedded first; useless for finding existing copies.

### 3.2 Rust hash crates

| Crate | Latest (date) | Licence | State | Verdict |
|---|---|---|---|---|
| [image_hasher](https://crates.io/crates/image_hasher) | 4.0.2 (2026-12-22), dl90 636k | MIT OR Apache-2.0 | very active (czkawka author); aHash (`Mean`), `Median`, dHash (`Gradient`, `VertGradient`, `DoubleGradient`), `Blockhash`, pHash = `Mean` + `preproc_dct()` | **ADOPT** |
| [img_hash](https://crates.io/crates/img_hash) | 3.2.0 (2021-05) | MIT OR Apache-2.0 | abandoned | IGNORE |
| [blockhash](https://crates.io/crates/blockhash) | 1.0.0 (2024-04) | MIT | quiet; covered by image_hasher | IGNORE |
| [imghash](https://crates.io/crates/imghash) | 2.0.0 (2026-04) | MIT | small; Python-ImageHash compatible | IGNORE |
| [rosetta-squint-hash](https://crates.io/crates/rosetta-squint-hash) | 1.0.3 (2026-12-09) | BSD-2 | port of Python ImageHash incl. wHash and crop-resistant hash; 0 stars | WATCH |
| [pdq-rs](https://crates.io/crates/pdq-rs) | 1.0.0 (2026-03) | MIT, vendors Meta C++ (BSD) | C++ shim; dihedral hashes | WATCH |
| [rust-pdq](https://github.com/3esmit/rust-pdq) | git only, created 2026-12-25 | NOASSERTION | pure Rust, bit-exact on 5 test images, faster than C++ | WATCH (too new) |
| [yume-pdq](https://crates.io/crates/yume-pdq) | 1.1.1 (2026-11) | Apache-2.0 | SIMD PDQ, "statistically compatible", not bit-exact | WATCH |
| [pdqhash](https://crates.io/crates/pdqhash) | 0.1.1 (2022) | Apache-2.0 | stale on crates.io | IGNORE |
| [image-compare](https://crates.io/crates/image-compare) | 0.5.0 (2025-08) | MIT | SSIM pixel verifier for candidate pairs only | WATCH |
| [hamming-bitwise-fast](https://crates.io/crates/hamming-bitwise-fast) | 1.2.0 (2026-12-14) | MIT OR Apache-2.0 | popcount helper used by similario | optional |

`image_hasher` caveats that shape the schema ([CHANGELOG](https://github.com/qarmin/img_hash/blob/master/CHANGELOG.md), [DECISIONS.md](https://github.com/qarmin/img_hash/blob/master/docs/DECISIONS.md), [BEST_PRACTICES.md](https://github.com/qarmin/img_hash/blob/master/docs/BEST_PRACTICES.md)):

- 3.0.0 (2024-12) fixed filter bugs that **changed hash values**; 4.0.0 (2026-12-12) added an `unstable_imagia` backend next to the default image-rs backend.
- Hashes from different backends, resize filters or the `fast_resize_unstable` feature are **not comparable**; the docs say not to store `fast_resize_unstable` hashes. (The survey called this feature `fast_image_unstable`; that name is wrong.)
- A known Blockhash divergence is still open and its fix will change Blockhash values ([TODO.md](https://github.com/qarmin/img_hash/blob/master/docs/TODO.md)).
- It depends on `image >=0.25,<0.26`, and `image` 0.26 (breaking) is already on `main` upstream ([CHANGES.md](https://github.com/image-rs/image/blob/main/CHANGES.md)). Expect a coordinated bump.
- Rotation/flip handling is **not** in image_hasher (the survey implied it was); czkawka does it by hashing up to 8 transformed copies itself.

Consequence: store `(algorithm, bits, resize filter, backend, crate major)` as a "hash profile" next to every hash and recompute on any change.

### 3.3 Learned embeddings

Three kinds of "similar" and which model family suits each:

| Kind | Example | Best tools |
|---|---|---|
| Near-duplicate / copy | resized, re-encoded, cropped, filtered copy | copy-detection models (SSCD), then DINOv2/v3; hashes until a crop appears; CLIP-family weak |
| Same moment / instance | burst frames, the same scene re-shot seconds later | metadata first; then DINOv2/v3 |
| Semantic | two sunsets | CLIP, SigLIP/SigLIP2, MobileCLIP, PE-Core. A false-positive risk for dedup |

Measured on DISC21, Meta's copy-detection benchmark ([arXiv 2610.04151](https://arxiv.org/html/2610.04151v1), 2026):

| Method | DISC21 muAP | Detection at 1e-7 pair false-positive rate | Recall@1, 70% centre crop |
|---|---|---|---|
| ISC21 winner (research weights) | 0.917 | 0.755 | - |
| SSCD ResNeXt101 | 0.823 | - | - |
| SSCD ResNet50 | 0.795 | 0.712 | 98% |
| DINOv2-B | 0.460 | 0.650 | - |
| DINOv2-S | 0.444 | 0.612 | 91% |
| PDQ | 0.295 | 0.495 | 0% |
| pHash | 0.240 | - | - |
| OpenCLIP B/32 | 0.234 | 0.356 | - |

DISC21 uses the same augmentation library SSCD trained on, so SSCD's lead is overstated on real photos. CLIP scores at pHash level for copy detection, which matches Immich users' experience (below).

Model facts (licence of the **weights**, which is what matters for shipping):

| Model | Vision params | Dim | ONNX vision fp32 / int8 | Weights licence | Commercial / redistributable | Verdict |
|---|---|---|---|---|---|---|
| [DINOv2 ViT-S/14](https://huggingface.co/facebook/dinov2-small) | 22M | 384 | 84 / 23 MiB ([onnx-community](https://huggingface.co/onnx-community/dinov2-small-ONNX)) | Apache-2.0 | yes | **ADOPT for stage 2** |
| DINOv2 ViT-B/14 | 87M | 768 | ~330 MiB (est.) | Apache-2.0 | yes | option if S is too weak |
| [DINOv3 ViT-S/16](https://huggingface.co/facebook/dinov3-vits16-pretrain-lvd1689m) (Aug 2025) | 22M | 384 | 82 / 20 MiB | [DINOv3 License](https://ai.meta.com/resources/models-and-libraries/dinov3-license/): gated, use restrictions, "Built with DINOv3" on redistribution, terms changeable | conditional; do not bundle | WATCH (no DISC21 numbers yet) |
| [SSCD](https://github.com/facebookresearch/sscd-copy-detection) R50 / RX101 (2022) | ~25M / larger | 512 / 1024 | 94 / 170 MiB TorchScript; community ONNX only | code MIT (repo archived); weights trained on non-commercial data, "cannot be shipped as released" (2610.04151) | no | optional user-downloaded "best accuracy" mode at most |
| CLIP ViT-B/32 (OpenAI) | ~88M | 512 | 335 / 84 MiB | MIT | yes | IGNORE for dedup (semantic) |
| [SigLIP2 B/16](https://huggingface.co/google/siglip2-base-patch16-224) | ~93M (est.) | 768 | 354 / 90 MiB | Apache-2.0 | yes | IGNORE for dedup; only for future text search |
| [MobileCLIP / MobileCLIP2](https://huggingface.co/apple/MobileCLIP2-S0) (Apple, 2025) | 11-86M | 512 (unverified) | community ONNX | apple-amlr, research only | no | IGNORE (licence) |
| PE-Core B16 (Meta 2025) | 0.09B | 1024 | none found | Apache-2.0 | yes | IGNORE (semantic, no ONNX) |
| MetaCLIP 2 | 390M total | - | - | CC-BY-NC-4.0 | no | IGNORE |
| CopyNCE (ICCV 2025, [arXiv 2602.17484](https://arxiv.org/abs/2602.17484)) | ViT-B | 256 | - | weights unverified | ? | WATCH |

CPU cost (est.): 5-15 ms per image for ViT-S/ResNet50-class models with ONNX Runtime on 8 cores, 15-40 ms for ViT-B. At 100k photos that is roughly 10-25 min for DINOv2-S, and HEIC decode (50-130 ms per 12 MP image) usually costs more than the model.

### 3.4 Running models from Rust (and Nix)

| Runtime | Latest | Pure Rust | Has the models we want | Nix fit |
|---|---|---|---|---|
| [ort](https://crates.io/crates/ort) | 2.0.0-rc.15 (2026-10-19); still RC | no (ONNX Runtime C++) | any ONNX (DINOv2-S, SSCD exports) | works with `load-dynamic` + `ORT_DYLIB_PATH` pointing at nixpkgs `onnxruntime`; default `api-31` needs ORT >= 1.31: nixpkgs master has 1.32.0, **nixos-26.05 has 1.24.4** (use `api-24`), 25.11 has 1.22. `ORT_STRATEGY=system` is a 1.x leftover that rc.15 ignores ([vars.rs](https://raw.githubusercontent.com/pykeio/ort/v2.0.0-rc.15/ort-sys/build/vars.rs)) |
| [fastembed](https://crates.io/crates/fastembed) | 8.1.2 (2026-12-25) | no (ort, pins `api-24`) | CLIP B/32, ResNet50, Unicom, nomic-vision. **No DINOv2, SSCD or SigLIP** | as ort; downloads weights from Hugging Face at runtime |
| [candle](https://crates.io/crates/candle-transformers) | 0.11.1 (2026-10-31) | yes | DINOv2 (+reg4), CLIP, SigLIP incl. SigLIP2, MobileCLIP; no DINOv3/SSCD | easiest: no C++; safetensors weights |
| [rten](https://crates.io/crates/rten) | 0.28.0 (2026-11-08) | yes | any ONNX whose operators it supports; CPU only; ~20% slower than ORT in its author's 2024 benchmark ([post](https://robertknight.me.uk/posts/rten-2024/)) | easy; DINOv2 operator coverage unverified |
| [tract](https://crates.io/crates/tract-onnx) | 0.23.12 (2026-12-18) | yes | ONNX/NNEF; much slower on ViTs | easy, slow |
| [burn](https://crates.io/crates/burn) | 0.22.1 (2026-12-21) | yes | ONNX import via codegen, uneven | overkill |

Model weights: fetch at runtime into a cache with a pinned Hugging Face commit, or for hermetic tests `fetchurl` `https://huggingface.co/<repo>/resolve/<sha>/<file>` with a hash. Never put DINOv3, SSCD or MobileCLIP weights into a redistributed closure.

### 3.5 Video and "same moment" cases

Video options:

| Option | Version | How | Verdict |
|---|---|---|---|
| [similario_core](https://crates.io/crates/similario_core) | 0.2.1 (2026-07-06), MIT, 4 commits, "developed with the assistance of AI" | ffmpeg extracts 5 windows x 16 frames of 16x16 grey; 3D DCT gives 1000-bit hashes per window; duration bucket +-20%; sub-clip alignment; anti-daisy-chain clustering; optional audio (rusty-chromaprint). Explicit-path API (`compute_signatures`, `compare::find_similar`). Writes `~/.cache/similario` unless told not to | **ADOPT later** (only real candidate; immature) |
| [vid_dup_finder_lib](https://crates.io/crates/vid_dup_finder_lib) | 0.4.0 (2025-04), quiet | spatial + temporal DCT over first 30 s; durations within ~5% | fallback |
| TMK+PDQF / vPDQ (Meta, C++) | maintained in [ThreatExchange](https://github.com/meta/ThreatExchange) | per-frame PDQ; TMK same-length only; vPDQ clip matching | IGNORE (C++ only; rust-vpdq git-only) |
| videohash (Python 3.0.1, 2022; Rust 0.1.1, 2024) | stale | frame collage hash | IGNORE |
| DIY: [ffmpeg-sidecar](https://crates.io/crates/ffmpeg-sidecar) 2.7.1 + image_hasher | - | keyframes at fixed fractions of duration | fallback if similario stalls |

Phone re-encodes keep duration, so bucketing by duration (from `nom-exif` or ffprobe) removes almost all candidate pairs before any frame is decoded.

"Same moment" signals (exact, cheap, and the case where both hashes and CLIP behave worst):

| Case | Linking signal | Rust reader |
|---|---|---|
| Live Photo (still + MOV) | still: Apple MakerNote tag 0x0011 ContentIdentifier; MOV: QuickTime key `com.apple.quicktime.content.identifier` ([ExifTool Apple](https://exiftool.org/TagNames/Apple.html)) | still: `nom-exif` raw MakerNote bytes + a ~50-line Apple MakerNote parser (header `Apple iOS\0`, IFD at offset 14); MOV: **not exposed by nom-exif 3.8.3** (drops unknown mdta keys, `src/mov.rs`), so upstream a patch or use ffprobe tags (unverified) |
| Apple burst | MakerNote 0x000B BurstUUID | same parser |
| Android burst | filename patterns (`..._BURST000_COVER`, `PXL_<ts>.<tag>-NN.COVER`, Samsung `_001`) plus capture time | filename + EXIF time |
| HEIC + JPEG | same basename, same capture time; iCloud "Most Compatible" or USB transfer conversion ([Apple 116944](https://support.apple.com/en-us/116944)) | EXIF time; whether converted JPEGs keep the MakerNote is unverified |
| RAW + JPEG | same basename, DateTimeOriginal + SubSec within 1 s (digiKam, [immich-go series](https://github.com/simulot/immich-go/blob/main/internal/groups/series/series.go)) | EXIF time |
| Motion Photo (Pixel/Samsung) | XMP `Camera:MotionPhoto=1` + Container directory; video appended ([spec](https://developer.android.com/media/platform/motion-photo-format)) | `nom-exif` `has_embedded_track()` |
| Google Takeout edited copy | `-edited` suffix (localized, may be truncated near 47 chars), often no JSON sidecar ([immich-go notes](https://github.com/simulot/immich-go/blob/main/docs/misc/google-takeout.md)) | filename |

Immich links Live Photos by `ContentIdentifier || MediaGroupUUID` and extracts Motion Photo videos ([metadata.service.ts](https://github.com/immich-app/immich/blob/main/server/src/services/metadata.service.ts)); osxphotos groups Live/burst/RAW+JPEG on import; czkawka has no awareness of any of these.

### 3.6 Decoding prerequisites

A hash or embedding is only as good as the pixels it sees. Orientation is the classic trap: hash the unrotated pixels and a rotated copy looks unrelated.

| Need | Option | Latest | Licence | Verdict |
|---|---|---|---|---|
| JPEG/PNG/WebP/TIFF + orientation | [image](https://crates.io/crates/image) `ImageDecoder::orientation()` + `DynamicImage::apply_orientation()` (since 0.25.4) | 0.25.10 (2026-03-10); 0.26 breaking pending | MIT OR Apache-2.0 | ADOPT |
| HEIC/HEIF | [libheif-rs](https://crates.io/crates/libheif-rs) with the `image` feature (decoder hook) | 3.1.0 (2026-12-18), libheif 1.23.7 | MIT wrapper; libheif/libde265 LGPL-3 | **ADOPT**. Default feature `v1_23` needs libheif 1.23: nixpkgs master has 1.23.7 (the local `~/src/nixpkgs-upstream` checkout from 2026-02 has 1.20.2, so pin `v1_20` there). libheif applies HEIF rotation/mirror boxes by default (`ignore_transformations = 0`), so **do not also apply EXIF orientation** to HEIC |
| HEIC pure Rust | [heic-decoder](https://crates.io/crates/heic-decoder) | 0.1.1 (2026-10-20), 3 stars | MIT OR Apache-2.0 | WATCH |
| HEIC pure Rust | [heic](https://crates.io/crates/heic) (imazen) | 0.2.1 (2026-12-09) | AGPL-3.0 or commercial | IGNORE (licence) |
| Everything in one pure-Rust stack | [imagia](https://crates.io/crates/imagia) (czkawka 13's new stack: HEIC, RAW previews, orientation) | 0.4.1 (2026-12-22), first release 2026-12-12 | MIT AND BSD AND IJG | WATCH (two weeks old) |
| AVIF decode | `image` feature `avif-native` (dav1d C library + mp4parse) or libheif with dav1d | dav1d crate 0.12.1 | MIT/BSD | ADOPT if AVIF appears |
| RAW | [rawler](https://crates.io/crates/rawler) (dnglab): use the embedded JPEG preview, not a full demosaic | 0.8.0 (2026-08-30) | LGPL-2.1 | ADOPT if RAW is in scope (LGPL static linking needs a licence note) |
| RAW | [rawloader](https://crates.io/crates/rawloader) | 0.37.2 (2026-08) | LGPL-2.1 | IGNORE (fewer cameras) |
| JPEG XL | [jxl-oxide](https://crates.io/crates/jxl-oxide) | 0.12.6 (2026-05) | MIT OR Apache-2.0 | WATCH |
| Fast JPEG for hashing | [turbojpeg](https://crates.io/crates/turbojpeg) 1/8-scale DCT decode | 1.6.0 (2026-12-13) | Unlicense OR MIT | WATCH (only if decode dominates; changes hash inputs, so part of the hash profile) |
| Metadata | [nom-exif](https://crates.io/crates/nom-exif) | 3.8.3 (2026-12-29) | MIT (crates.io shows "non-standard" because of `license-file`) | **ADOPT**: EXIF for JPEG/HEIC/AVIF/some RAW, MOV/MP4 duration and creation time, Motion Photos, raw MakerNote |
| Metadata | [kamadak-exif](https://crates.io/crates/kamadak-exif) | 0.6.2 (2026-11-05) | BSD-2 | fallback (images only) |

### 3.7 Search structures and the SQLite index

Scale (est.): a 64-bit XOR+popcount is about 1 ns, so one query against 1M hashes is about 1 ms and all pairs over 100k hashes take seconds on all cores; all pairs over 1M need an index. 384-d float embeddings, all pairs over 100k: minutes with SIMD.

| Option | Latest | Language | Hamming | Lives where | Fit with rusqlite |
|---|---|---|---|---|---|
| **MIH in plain SQL** | - | SQL + Rust | yes | SQLite | **best for hashes**: four indexed 16-bit chunk columns; any hash within distance 3 shares at least one chunk exactly (pigeonhole), larger radii via chunk neighbours or more chunks; verify with popcount in Rust. Meta documents the same layout for PDQ ([README-MIH](https://github.com/meta/ThreatExchange/blob/main/pdq/README-MIH.md)) |
| Brute force popcount | - | Rust | yes | memory | fine up to a few hundred thousand images |
| [bk-tree](https://crates.io/crates/bk-tree) | 0.5.0 (2023-03) | Rust | yes | memory, rebuilt per run | czkawka's choice (vendored on master); simple |
| [sqlite-vec](https://github.com/asg017/sqlite-vec) | 0.1.9 (2026-03-31); 0.1.10-alpha.4 (2026-05) with DiskANN/IVF | C, single file, `sqlite-vec` crate | `bit[N]` + `vec_distance_hamming()`; `float[N]` cosine | inside the SQLite file | **best for embeddings** in-database; pre-1.0, stable release is brute force only, no release for 7 months. The survey's IGNORE assumed redb and no longer applies |
| [usearch](https://crates.io/crates/usearch) | 2.26.6 (2026-10-31) | C++ via cxx | yes | sidecar file (mmap) | only past ~1M items |
| [hnsw_rs](https://crates.io/crates/hnsw_rs) | 0.3.5 (2026-10-09) | Rust | yes | sidecar (serde dump) | pure-Rust alternative to usearch |
| instant-distance | 0.6.1 (2023) | Rust | custom | sidecar | IGNORE (stale) |
| libSQL / Turso | 0.10.1 / 0.8.4 (2026-12) | C fork / Rust rewrite | libSQL yes (1-bit), Turso no | own DB file | IGNORE: replaces rusqlite |
| [LanceDB](https://crates.io/crates/lancedb) | 0.42.1 (2026-11-30) | Rust (Arrow/DataFusion) | yes | second store | IGNORE: heavy, a second database |
| sqlite-vss | 0.1.2 (2023) | C++/Faiss | - | - | IGNORE: deprecated by its author |

### 3.8 Existing tools: reuse instead of DIY?

| Tool | How it finds similar media | Machine-readable output | Reusable from Rust? | Licence, last release |
|---|---|---|---|---|
| **czkawka / krokiet** | image_hasher (default Gradient, 16x16 = 256 bits, Nearest filter, distance 5), BK-tree, parent assignment + union-find group merge; optional 8-orientation hashing; videos via similario_core; cache keyed by path + size + mtime | `czkawka_cli image ... -p out.json` (pretty) or `-C` (compact); hashes are **not** included | library: MIT but heavy (audio codecs, archives, PDF, i18n, trash; no features to trim), about two breaking majors a year (6.0 2023 to 12.0 2026, 13.0 pending with a new image stack), runs its own directory walk, localized error strings | MIT core / GPL app; 12.0.2 (2026-09-09) |
| **Immich** | CLIP-family embeddings (default `ViT-B-16-SigLIP2__webli` for new installs since v4.0.0; existing installs keep ViT-B-32), top-64 neighbours, cosine `maxDistance` 0.01 (0.001-0.1), Postgres + VectorChord | `GET /api/duplicates` returns groups with `suggestedKeepAssetIds` | via REST; external-library checksums are SHA-1 of the **path**, so mapping back to files needs path prefixes | AGPL-3.0; v4.0.1 (2026-12-21) |
| PhotoPrism | perceptual hash for sorting only ("not for stacking or duplicates"); stacks by name/time/UUID | duplicates API unconfirmed (#1308) | no | AGPL-3.0; 2026-12-23 |
| digiKam | Haar wavelet signatures in a separate similarity DB, 90-100% range; manual RAW+JPEG and burst grouping | GUI only | no | GPL-2.0+; 9.2.0 (2026-11-29) |
| dupeGuru | 15x15 average-colour grid, all pairs; EXIF time mode | CSV/XHTML | no | GPL-3.0; 4.3.1 (2022), maintenance only |
| imagededup (idealo) | p/d/w/aHash (distance 10) and CNN (cosine 0.9) | JSON | Python | Apache-2.0; 0.3.3.post2 (2025-08) |
| geeqie | RGB or pHash, 85-95% | `--dupes-export-json` | no | GPL-2.0; 3.6 (2026-12-09) |
| AntiDupl.NET | SSIM etc.; DINOv2 on master | unverified | Windows C++ | MIT; 2.3.13 (2026-04) |
| AllDup / Duplicate Photo Cleaner | a/b/d/m/pHash with rotations / proprietary | CSV/XLSX | no | freeware / commercial; 2025-12 |
| difPy, findimagedupes | MSE on 50 px thumbnails / 256-bit fingerprint | JSON / text | Python / Perl | MIT 2025 / GPL 2022 |
| fclones, rmlint, jdupes | **exact only** | JSON | fclones crate (exact) | MIT / GPL / MIT |
| Ente | on-device CLIP (mobile) | none | no | AGPL-3.0 |
| Apple Photos | built-in Duplicates album (iOS 16+), exact and near-identical, Merge action ([Apple](https://support.apple.com/guide/iphone/merge-duplicate-photos-and-videos-iph1978d9c23/ios)); criteria undocumented | none | no | proprietary |
| Google Photos | skips exact re-uploads; stacks similar burst photos ([help](https://support.google.com/photos/answer/14169846)) | none | no | proprietary |
| OneDrive, Amazon Photos | none / upload-time skip | none | no | proprietary |

Immich's known weaknesses are instructive: burst frames sit 0.05-0.17 apart while the maximum threshold is 0.1, so bursts are missed ([discussion #32805](https://github.com/immich-app/immich/discussions/32805)); similar scenes are proposed; a model change once rebuilt the index on an empty table ([#34302](https://github.com/immich-app/immich/issues/34302)). Its review UI is a good blueprint, though: it pre-selects the keeper by file size, then EXIF richness, and merges albums, rating, tags and location onto the keeper ([docs](https://github.com/immich-app/immich/blob/main/docs/docs/features/duplicates-utility.md)).

## 4. Why this over the alternatives

Leverage options considered and rejected for the core path:

- **B. Depend on `czkawka_core`.** Rejected: it brings in audio, archive, PDF and localization dependencies with no way to trim them, breaks its API about twice a year (13.0 is about to replace its whole image stack), walks directories itself so it cannot consume wupdedup's index rows or cloud entries, and its results carry no hashes. Its algorithm is MIT; copying the threshold table, orientation hashing and group merging (with attribution) gets the value without the weight.
- **C. Shell out to `czkawka_cli` and import its JSON.** Rejected as the core (separate binary, undocumented JSON that changes between majors, no hashes, command-line length limits on long file lists, its own cache in `~/.cache/czkawka`). Kept as an optional **second opinion** for evaluation.
- **D. Delegate to Immich (`GET /api/duplicates`).** Rejected as the core: requires a running Immich holding the same photos, its CLIP-family model is semantic (bursts missed, similar scenes proposed), and external-library assets cannot be mapped back by content hash. Kept as an optional importer for owners who run Immich anyway.
- **E. Never build similarity; hand off to czkawka or Immich** (D5 option C). Rejected for the same reason D5 gave: neither tool knows wupdedup's cross-source provenance, and the cheap stages below cost little once the index is sound.

Technical options considered and rejected inside the DIY path:

- **PDQ instead of pHash for stage 1.** Not now: 256-bit, needs C++ (pdq-rs) or a four-day-old pure-Rust port, and on the dominant case (resize/re-encode) a 64-bit pHash is as good. Its strengths (rotation via dihedral hashes, quality gate) are covered by opt-in 8-orientation hashing and by stage 2. Revisit if rotated copies are common in the labelled set.
- **dHash or aHash as the stored hash.** aHash has 40x pHash's false-positive rate in Jain 2022; dHash is fine and cheaper but pHash is the better-measured, more edit-tolerant choice. (Storing both is cheap if the evaluation favours dHash.)
- **CLIP / SigLIP2 / MobileCLIP for stage 2.** Rejected: semantic models score at pHash level on copy detection and propose similar scenes; MobileCLIP weights are research-only. SigLIP2 stays a candidate only if text search ("photos of the dog") ever becomes a goal, which is out of scope.
- **SSCD as the default model.** Best measured accuracy, but its weights are not licensed for redistribution. At most a user-downloaded opt-in.
- **DINOv3 as the default model.** No copy-detection numbers yet and a restrictive, changeable licence; DINOv2-S is Apache-2.0 and measured.
- **fastembed-rs.** Convenient, but it offers none of the right models (no DINOv2, SSCD or SigLIP).
- **HNSW / usearch / LanceDB now.** Unnecessary below about a million items; SQL chunk lookup plus popcount (hashes) and brute force or sqlite-vec (embeddings) keep everything in the one SQLite file D1 chose.
- **Pure-Rust HEIC (heic-decoder, imagia) now.** Months old; libheif is the standard and is in nixpkgs. Revisit in 2027.
- **Hashing every file.** Wasteful: hash one representative per BLAKE3 content group, since exact copies have identical pixels.

## 5. The recommended stack, staged

```
scan ──► exact (BLAKE3/MD5, exists) ──► one representative per content hash
          │
          ├─ STAGE 0  same moment   ──► metadata only: Live Photo IDs, BurstUUID, RAW+JPEG,
          │                             HEIC+JPEG, Motion Photo, Takeout -edited     (certain)
          ├─ STAGE 1  near-dup hash  ──► pHash-64 on oriented pixels, SQL MIH lookup,
          │                             distance <= T1 (start 8)                      (cheap)
          ├─ STAGE 2  embedding (opt) ──► DINOv2-S/14 cosine on stage-1 candidates
          │                             plus a kNN pass for crops                     (cargo feature)
          └─ VIDEO    (later)         ──► duration bucket, then similario_core
                                    ──► plan file: review[] groups, never executed by apply
```

**Stage 0: same moment (metadata, no pixels).**
- `nom-exif` for capture time, duration, Motion Photo flag and raw Apple MakerNote; a small in-repo parser for ContentIdentifier and BurstUUID; ffprobe or a nom-exif patch for the MOV content identifier.
- Filename rules for RAW+JPEG, HEIC+JPEG, Android bursts and Takeout `-edited`, always gated by capture time within 1 s.
- Output kinds: `live_photo_pair`, `burst`, `raw_jpeg_pair`, `heic_jpeg_pair`, `motion_photo`, `edited_copy`. Pairs (Live Photo, RAW+JPEG) are reported as "belong together", not "delete one".

**Stage 1: perceptual hash.**
- Decode: `image` 0.25 + `libheif-rs` 3.x `image` hook (nixpkgs `libheif`), `rawler` embedded preview for RAW, `apply_orientation()` for non-HEIC formats.
- Hash: `image_hasher` 4.x, default image-rs backend, `Mean` + `preproc_dct()` (pHash), 8x8 = 64 bits, fixed resize filter, no `fast_resize_unstable`. Optional 8-orientation hashing behind a flag (8x rows).
- Store: SQLite table `perceptual_hash(content_blake3, profile_id, hash INTEGER, c0, c1, c2, c3)` with indexes on each 16-bit chunk, plus `hash_profile(id, algorithm, bits, filter, backend, crate_version)`. Keyed by content hash, so a file copied to five clouds is hashed once.
- Match: chunk lookup, popcount verify, distance <= T1 (start at 8 of 64, tuned by the evaluation). Union-find to merge pairs into groups, with czkawka's parent assignment to avoid long chains.

**Stage 2: embedding (opt-in cargo feature `embeddings`).**
- Model: DINOv2 ViT-S/14 (Apache-2.0), 384-d, int8 ONNX 23 MiB or safetensors for candle; downloaded once at a pinned commit, never bundled with other licences.
- Runtime: decide by a short spike (open question 3): `ort` with `load-dynamic` against nixpkgs `onnxruntime` (fastest, C++), or `candle` (pure Rust, has DINOv2, slower).
- Use: re-score stage-1 candidates (cuts false positives on similar scenes) and run a nearest-neighbour pass to find crops and edits that stage 1 missed. Vectors stored as f32 BLOBs in SQLite; brute force in Rust, or `sqlite-vec` `vec0` if it proves stable.

**Video (later than images).** Duration bucket (+-1-2 s) from `nom-exif`; Live Photo MOVs handled by stage 0, not visually; then `similario_core` with its cache disabled. Fallback: keyframes via `ffmpeg-sidecar` + image_hasher.

**How results surface in the plan file.** Exact-duplicate actions stay in `actions[]`. Similarity goes into a separate `review[]` list that `apply` refuses to execute; the owner promotes a group by editing it into an explicit action (or a later `plan --accept <group-id>` does that), and `apply` re-verifies as usual. Sketch:

```json
{
  "review": [
    {
      "id": "sim-000123",
      "kind": "near_duplicate",
      "evidence": [
        {"stage": "phash", "profile": "phash64-mean-dct-lanczos3-imagers-4", "distance": 4},
        {"stage": "dinov2s14", "cosine_distance": 0.031}
      ],
      "members": [
        {"blake3": "9f2c...", "paths": ["local:/photos/2019/IMG_4512.HEIC"], "width": 4032, "height": 3024, "bytes": 2913456},
        {"blake3": "41ab...", "paths": ["smugmug:Family/2019/IMG_4512.jpg"], "width": 2048, "height": 1536, "bytes": 610233}
      ],
      "suggested_keep": "9f2c...",
      "suggested_reason": "largest resolution, original format, richest EXIF",
      "action": "none"
    },
    {
      "id": "sm-000045",
      "kind": "live_photo_pair",
      "evidence": [{"stage": "metadata", "content_identifier": "A1B2..."}],
      "members": ["..."],
      "action": "none"
    }
  ]
}
```

The keeper suggestion follows Immich's rule (largest file/resolution, then most EXIF), extended with "original format over converted" and "local over cloud-only".

**Evaluation method.**
- Build a labelled set from the owner's own library, about 300-500 pairs: exact copies, cross-cloud resizes (SmugMug, Google), HEIC/JPEG conversions, Takeout edits, crops, rotations, bursts, and hard negatives (same place, different photo). Store it as a CSV of `(path_a, path_b, label, class)` outside the repo (personal photos); keep a small synthetic, licence-clean set (public-domain images plus generated resizes, crops, recompressions and rotations) in the repo as test fixtures.
- Metrics: precision and recall per class at each threshold, a precision-recall curve for T1 and the stage-2 cosine cut, and "review load" (proposed groups per 1,000 photos). Target: precision >= 0.95 on the proposed queue, recall reported per class so known blind spots (crops for stage 1) are explicit.
- Second opinions: run `czkawka_cli image -p out.json` and, if available, Immich `GET /api/duplicates` on the same set and diff the groups.
- Regression: a test that recomputes fixture hashes and fails when a dependency bump changes hash values (as image_hasher 3.0 did), forcing a new hash profile.

## 6. Before and after

| Aspect | Before (today) | After stage 0+1 | After stage 2 (opt-in) |
|---|---|---|---|
| Live Photo still + video | unrelated files | linked pair, "keep together" | same |
| HEIC + converted JPEG | unrelated | "same moment" pair for review | same |
| SmugMug resize of a local original | unrelated | near-duplicate group, distance shown | confirmed by embedding |
| Takeout crop/brighten edit | unrelated | found only if the crop is small | found (crop-robust) |
| Burst frames | unrelated | grouped by BurstUUID/filename + time | same |
| Two different sunsets | unrelated | rarely proposed (pHash is not semantic) | filtered further by embedding |
| Rotated copy | unrelated | found only with 8-orientation flag | found |
| Similar videos | unrelated | unrelated (video stage later) | unrelated until the video stage |
| Plan file | exact actions only | `actions[]` + `review[]` (never executed) | evidence includes cosine distance |
| Build / Nix | no image deps | + `image`, `image_hasher`, `libheif-rs` (pkgs.libheif), `nom-exif`, optional `rawler` | + `ort` (pkgs.onnxruntime) or `candle`, a 23 MiB model download |

## 7. Consequences and blast radius

- **New dependencies** (stage 1): `image` 0.25, `image_hasher` 4.x, `libheif-rs` 3.x (links LGPL libheif/libde265 dynamically from nixpkgs), `nom-exif`; `rawler` (LGPL-2.1, statically linked, needs a licence note) only if RAW is in scope. `image_hasher` and `image` must be bumped together when `image` 0.26 ships.
- **Nix**: libheif feature level must match the pinned nixpkgs (`v1_23` on current master, `v1_20` on the local 2026-02 checkout). Stage 2 adds onnxruntime (version-sensitive: `api-24` on nixos-26.05) or nothing extra with candle; model weights are a runtime download or a `fetchurl` in checks.
- **Runtime cost**: decode dominates; about 50-130 ms per 12 MP HEIC, under 1 ms per hash, 5-15 ms per image for DINOv2-S (est.). At 100k photos, stage 1 is roughly 1-3 CPU-hours of decode split across cores, done once per content hash and cached in SQLite.
- **Schema**: two small tables (hash profile, perceptual hash) keyed by BLAKE3, plus an optional embedding table; all rebuildable, consistent with D1's "DB is a cache".
- **Safety**: nothing in this stage can delete or link a file; it only adds `review[]` entries. The existing plan/apply re-verification is unchanged.
- **Disk**: a few dozen bytes per image for hashes, about 1.5 KB per image for f32 embeddings (150 MB per 100k).
- **Maintenance risk**: `image_hasher` and `similario_core` share one maintainer (czkawka's); `ort` is still a release candidate; `sqlite-vec` is pre-1.0 and quiet since May 2026. Each sits behind a small module boundary so it can be swapped.

## 8. Not in scope

- Any automatic deletion or linking based on similarity, at any confidence.
- Semantic or text search ("find beach photos"), faces, object tags: Immich's job.
- A GUI for reviewing groups (the plan file is the review surface; Immich can be the viewer).
- Audio fingerprinting / similar music (`rusty-chromaprint`), documents.
- PDQ, TMK+PDQF, vPDQ, NeuralHash, PhotoDNA.
- Bundling model weights in the repo or Nix closure.
- Hashing cloud-only files that are not downloaded; stage 1 runs on local bytes or downloaded copies only (server thumbnails would need their own hash profile; a later idea).
- Building any of this before D1-D4 land (per D5).

## 9. Open questions (recommendation first)

1. **Overall approach:** (recommended) DIY in wupdedup, copying czkawka's MIT algorithm, with czkawka_cli and Immich only as optional second opinions / depend on `czkawka_core` / shell out to `czkawka_cli` as the engine / delegate to Immich.
2. **Stage-1 hash:** (recommended) 64-bit pHash (`Mean` + DCT) / 64-bit dHash (cheaper, slightly weaker on edits) / 256-bit PDQ via pdq-rs (C++, rotation-aware).
3. **Stage-2 runtime, if built:** (recommended) decide by a one-day spike measuring DINOv2-S on 1,000 photos with `ort` (load-dynamic, nixpkgs onnxruntime) vs `candle` (pure Rust); default to `candle` if it is within 2x, for the simpler Nix build / `ort` outright / `rten`.
4. **Stage-2 model:** (recommended) DINOv2 ViT-S/14, Apache-2.0 / DINOv2 ViT-B/14 (more accurate, 4x cost) / SSCD as a user-downloaded opt-in (best accuracy, non-commercial weights) / DINOv3 (wait for benchmarks and licence clarity).
5. **Stage 0 scope:** (recommended) build it first, before any pixel work, since it is exact and catches the cases both hashes and CLIP get wrong / fold it into stage 1 / skip.
6. **RAW support:** (recommended) only if the owner's library actually has RAW files (rawler previews, LGPL note) / always / never.
7. **Video:** (recommended) after images, duration bucket + `similario_core` once it has a few more releases / DIY keyframe hashes now / never.
8. **Evaluation set:** (recommended) owner labels about 300-500 pairs from the real library (kept outside the repo) plus a synthetic fixture set in the repo / synthetic only / none.

## 10. Corrections to earlier docs found during this research

- [Ecosystem survey area 4](ecosystem-survey-2026.md#area-4-near-duplicate--similarity-detection-in-rust-state-as-of-2026-12-28): the image_hasher feature is `fast_resize_unstable`, not `fast_image_unstable`; rotation/flip invariance is czkawka's own code, not image_hasher's; sqlite-vec's IGNORE assumed redb and is obsolete after D1 (it has `bit[N]` Hamming search since 0.1.x); Immich's SigLIP2 default applies to new installs only; MobileCLIP weights are research-only; SSCD weights are not redistributable.
- Survey line 66 and area 4 context say wupdedup pins `image_hasher = 2.0`; it was removed together with `image = 0.25` in T3.0 (commit 9b57ee7, "Remove 15 unused dependencies").
- czkawka 12.0.2 (released) uses image_hasher 3.x, the `bk-tree` crate, `little_exif` and optional libheif; master (13.0, unreleased) moved to image_hasher 4.0.2 with the `imagia` stack and a vendored BK-tree. czkawka never uses `preproc_dct()`, so it offers no true pHash.
- ThreatExchange moved from `facebook/ThreatExchange` to `meta/ThreatExchange` (active, not archived).
