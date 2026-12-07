#!/usr/bin/env node
import fs from 'node:fs';
import path from 'node:path';
import { performance } from 'node:perf_hooks';
import { fileURLToPath, pathToFileURL } from 'node:url';
import zlib from 'node:zlib';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, '..');
const demoDir = process.env.WASM_PKG_DIR || '/home/antigravity/TarVanimelde/packjpg-wasm-demo';
const baseDir = path.join(repoRoot, 'target', 'emscripten_baseline');
const benchDir = path.join(repoRoot, 'target', 'bench_corpus');

function median(arr) {
	const sorted = [...arr].sort((a, b) => a - b);
	const m = Math.floor(sorted.length / 2);
	return sorted.length % 2 === 0 ? (sorted[m - 1] + sorted[m]) / 2 : sorted[m];
}

function sizeStats(filePath) {
	const raw = fs.readFileSync(filePath);
	const gz = zlib.gzipSync(raw, { level: 9 });
	const br = zlib.brotliCompressSync(raw, {
		params: { [zlib.constants.BROTLI_PARAM_QUALITY]: 11 },
	});
	return { raw: raw.byteLength, gz: gz.byteLength, br: br.byteLength };
}

function makeSyntheticJpeg(widthPx, heightPx) {
	const out = [0xff, 0xd8];
	const push16 = (v) => out.push((v >> 8) & 0xff, v & 0xff);
	out.push(0xff, 0xdb);
	push16(67);
	out.push(0x00, ...Array(64).fill(8));
	out.push(0xff, 0xc0);
	push16(11);
	out.push(8);
	push16(heightPx);
	push16(widthPx);
	out.push(1, 1, 0x11, 0);
	for (const tcTh of [0x00, 0x10]) {
		out.push(0xff, 0xc4);
		push16(20);
		out.push(tcTh, 1, ...Array(15).fill(0), 0x00);
	}
	out.push(0xff, 0xda);
	push16(8);
	out.push(1, 1, 0x00, 0, 63, 0);
	const blocks = Math.ceil(widthPx / 8) * Math.ceil(heightPx / 8);
	const totalBits = blocks * 2;
	const fullBytes = Math.floor(totalBits / 8);
	const remBits = totalBits % 8;
	const scan = new Uint8Array(fullBytes + (remBits > 0 ? 1 : 0));
	if (remBits > 0) scan[fullBytes] = (1 << (8 - remBits)) - 1;
	const header = Uint8Array.from(out);
	const eoi = Uint8Array.of(0xff, 0xd9);
	const jpg = new Uint8Array(header.length + scan.length + eoi.length);
	jpg.set(header, 0);
	jpg.set(scan, header.length);
	jpg.set(eoi, header.length + scan.length);
	return jpg;
}

async function createEmscriptenInstance() {
	const { default: createPackJPGModule } = await import(
		`${pathToFileURL(path.join(baseDir, 'packjpg.js')).href}?t=${Date.now()}_${Math.random()}`
	);
	const wasmBinary = fs.readFileSync(path.join(baseDir, 'packjpg.wasm'));
	const mod = await createPackJPGModule({ wasmBinary });
	return {
		peakBytes: () => mod.HEAPU8.buffer.byteLength,
		convert(bytes) {
			let inPtr = 0;
			let slotPtr = 0;
			let outPtr = 0;
			try {
				slotPtr = mod._pjg_wasm_alloc(8) >>> 0;
				const u32Init = new Uint32Array(mod.HEAPU8.buffer);
				u32Init[slotPtr >>> 2] = 0;
				u32Init[(slotPtr + 4) >>> 2] = 0;
				if (bytes.byteLength > 0) {
					inPtr = mod._pjg_wasm_alloc(bytes.byteLength) >>> 0;
					mod.HEAPU8.set(bytes, inPtr);
				}
				const ok = mod._pjg_wasm_convert(
					inPtr,
					bytes.byteLength,
					slotPtr,
					(slotPtr + 4) >>> 2 === 0 ? 0 : (slotPtr + 4) >>> 0,
					0,
					1
				);
				const heap = mod.HEAPU8;
				const u32Out = new Uint32Array(heap.buffer);
				outPtr = u32Out[slotPtr >>> 2] >>> 0;
				const outLen = u32Out[(slotPtr + 4) >>> 2] >>> 0;
				if (ok !== 1) throw new Error('Emscripten error');
				return heap.slice(outPtr, outPtr + outLen);
			} finally {
				if (outPtr) mod._pjg_wasm_free(outPtr);
				if (inPtr) mod._pjg_wasm_free(inPtr);
				if (slotPtr) mod._pjg_wasm_free(slotPtr);
			}
		},
	};
}

async function createRustWasmInstance(tag) {
	// Fresh module instance via packjpg.js query tag so linear memory measurement starts at baseline
	const wasmMod = await import(
		`${pathToFileURL(path.join(demoDir, 'packjpg.js')).href}?case=${tag}_${Date.now()}`
	);
	const wasmBinary = fs.readFileSync(path.join(demoDir, 'packjpg.wasm'));
	const exportsObj = await wasmMod.default({ module_or_path: wasmBinary });
	return {
		peakBytes: () => exportsObj.memory.buffer.byteLength,
		convert: (bytes) => wasmMod.convert(bytes, false, 1),
	};
}

async function main() {
	console.log('=== WASM Artifact Sizes ===');
	for (const [label, dir] of [
		['Rust wasm-bindgen', demoDir],
		['Emscripten C++', baseDir],
	]) {
		const wasm = sizeStats(path.join(dir, 'packjpg.wasm'));
		const js = sizeStats(path.join(dir, 'packjpg.js'));
		console.log(
			`${label.padEnd(20)} wasm: ${wasm.raw} B (gz ${wasm.gz} B, br ${wasm.br} B) | js: ${js.raw} B (gz ${js.gz} B, br ${js.br} B) | total_br: ${wasm.br + js.br} B`
		);
	}

	const specs = [
		['thumb_64x64_base', fs.readFileSync(path.join(benchDir, 'thumb_64x64_base.jpg')), 40],
		['web_1024x768_base', fs.readFileSync(path.join(benchDir, 'web_1024x768_base.jpg')), 7],
		['prog_1280x960_420', fs.readFileSync(path.join(benchDir, 'prog_1280x960_420.jpg')), 5],
		['photo_2048x1536_444', fs.readFileSync(path.join(benchDir, 'photo_2048x1536_444.jpg')), 3],
		['synthetic_4096x2560', makeSyntheticJpeg(4096, 2560), 3],
	];

	console.log('\n=== WASM Throughput & Fresh-Instance Peak Linear Memory ===');
	console.log(
		'case                   | rs_c_ms | em_c_ms | rs_d_ms | em_d_ms | rs_peak_MiB | em_peak_MiB'
	);

	for (const [name, jpg, iters] of specs) {
		const rs = await createRustWasmInstance(name);
		const em = await createEmscriptenInstance();

		const pjg = rs.convert(jpg);
		em.convert(jpg); // warmup
		rs.convert(pjg);
		em.convert(pjg);

		const rsC = [];
		const emC = [];
		const rsD = [];
		const emD = [];

		for (let i = 0; i < iters; i++) {
			let t0 = performance.now();
			const outRsC = rs.convert(jpg);
			rsC.push(performance.now() - t0);

			t0 = performance.now();
			const outEmC = em.convert(jpg);
			emC.push(performance.now() - t0);

			t0 = performance.now();
			rs.convert(outRsC);
			rsD.push(performance.now() - t0);

			t0 = performance.now();
			em.convert(outEmC);
			emD.push(performance.now() - t0);
		}

		console.log(
			`${name.padEnd(22)} | ${median(rsC).toFixed(2).padStart(7)} | ${median(emC).toFixed(2).padStart(7)} | ${median(rsD).toFixed(2).padStart(7)} | ${median(emD).toFixed(2).padStart(7)} | ${(rs.peakBytes() / (1024 * 1024)).toFixed(2).padStart(11)} | ${(em.peakBytes() / (1024 * 1024)).toFixed(2).padStart(11)}`
		);
	}
}

main().catch((err) => {
	console.error(err);
	process.exitCode = 1;
});
