# @tarvanimelde/packjpg-wasm

WebAssembly bindings and ES module SDK for [`packJPG-rs`](https://github.com/TarVanimelde/packJPG-rs), a pure-Rust port of [`packJPG`](https://github.com/TarVanimelde/packJPG) v2.5n for **100% bit-identical lossless JPEG ⇄ PJG recompression**.

## Usage (Browser & Node.js ≥ 18)

```js
import initPackJPG from '@tarvanimelde/packjpg-wasm';

const pjg = await initPackJPG();

// JPEG -> PJG
const compressed = pjg.compress(jpegUint8Array, {
  discardMeta: false,
  errTol: 1, // 1 = strict, 2 = permissive
});

// PJG -> byte-identical JPEG
const restored = pjg.decompress(compressed);
```

Auto-detect format (`"jpg"`, `"pjg"`, or `"unknown"`):

```js
const fmt = pjg.probeFormat(bytes);
const out = pjg.convert(bytes);
```

## License

`LGPL-3.0-or-later` — `packJPG` compression algorithm by Matthias Stirner / HTW Aalen University. See `LICENSE` and `COPYING`.
