#!/usr/bin/env node
import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, '..');
const demoDir = process.env.WASM_PKG_DIR || '/home/antigravity/TarVanimelde/packjpg-wasm-demo';

function sha256(bytes) {
	return crypto.createHash('sha256').update(bytes).digest('hex');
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
	if (remBits > 0) {
		scan[fullBytes] = (1 << (8 - remBits)) - 1;
	}
	const header = Uint8Array.from(out);
	const eoi = Uint8Array.of(0xff, 0xd9);
	const jpg = new Uint8Array(header.length + scan.length + eoi.length);
	jpg.set(header, 0);
	jpg.set(scan, header.length);
	jpg.set(eoi, header.length + scan.length);
	return jpg;
}

async function initEmscriptenBaseline() {
	const baseDir = path.join(repoRoot, 'target', 'emscripten_baseline');
	const { default: createPackJPGModule } = await import(
		pathToFileURL(path.join(baseDir, 'packjpg.js')).href
	);
	const wasmBinary = fs.readFileSync(path.join(baseDir, 'packjpg.wasm'));
	const mod = await createPackJPGModule({ wasmBinary });

	return {
		version() {
			return mod.UTF8ToString(mod._pjg_wasm_version() >>> 0);
		},
		convert(bytes, options = {}) {
			const discardMeta = Boolean(options.discardMeta);
			const errTol = options.errTol === undefined ? 1 : Number(options.errTol);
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
					(slotPtr + 4) >>> 0,
					discardMeta ? 1 : 0,
					errTol
				);
				const heap = mod.HEAPU8;
				const u32Out = new Uint32Array(heap.buffer);
				outPtr = u32Out[slotPtr >>> 2] >>> 0;
				const outLen = u32Out[(slotPtr + 4) >>> 2] >>> 0;
				if (ok !== 1) {
					const ptr = mod._pjg_wasm_last_error() >>> 0;
					throw new Error(ptr ? mod.UTF8ToString(ptr) : 'Emscripten conversion failed');
				}
				return heap.slice(outPtr, outPtr + outLen);
			} finally {
				if (outPtr) mod._pjg_wasm_free(outPtr);
				if (inPtr) mod._pjg_wasm_free(inPtr);
				if (slotPtr) mod._pjg_wasm_free(slotPtr);
			}
		},
	};
}

function collectTestInputs() {
	const list = [];
	const equivValid = path.join(repoRoot, 'target', 'equiv_corpus', 'valid');
	if (fs.existsSync(equivValid)) {
		const files = fs.readdirSync(equivValid).sort();
		// Include all key structural classes + diverse sample across dimensions/qualities (>= 60 files)
		const picked = [];
		for (const f of files) {
			if (
				picked.length < 64 ||
				f.includes('cmyk') ||
				f.includes('two_comp') ||
				f.includes('sof1') ||
				f.includes('prog_') ||
				f.includes('dri') ||
				f.includes('padbit0') ||
				f.includes('icc')
			) {
				if (fs.statSync(path.join(equivValid, f)).size <= 4 * 1024 * 1024) {
					picked.push(f);
				}
			}
		}
		for (const f of picked.slice(0, 72)) {
			list.push({ name: `valid/${f}`, bytes: fs.readFileSync(path.join(equivValid, f)), valid: true });
		}
	}

	const benchDir = path.join(repoRoot, 'target', 'bench_corpus');
	if (fs.existsSync(benchDir)) {
		for (const f of fs.readdirSync(benchDir).sort()) {
			if (f.endsWith('.jpg')) {
				list.push({ name: `bench/${f}`, bytes: fs.readFileSync(path.join(benchDir, f)), valid: true });
			}
		}
	}

	list.push({ name: 'synthetic/4096x2560', bytes: makeSyntheticJpeg(4096, 2560), valid: true });

	const equivPerm = path.join(repoRoot, 'target', 'equiv_corpus', 'permissive_only');
	if (fs.existsSync(equivPerm)) {
		for (const f of fs.readdirSync(equivPerm).sort()) {
			list.push({
				name: `permissive/${f}`,
				bytes: fs.readFileSync(path.join(equivPerm, f)),
				valid: false,
				tryPermissive: true,
			});
		}
	}

	const equivNeg = path.join(repoRoot, 'target', 'equiv_corpus', 'negative');
	if (fs.existsSync(equivNeg)) {
		for (const f of fs.readdirSync(equivNeg).sort().slice(0, 20)) {
			list.push({
				name: `negative/${f}`,
				bytes: fs.readFileSync(path.join(equivNeg, f)),
				valid: false,
				tryPermissive: true,
			});
		}
	}

	return list;
}

async function main() {
	const { initPackJPG } = await import(pathToFileURL(path.join(demoDir, 'packjpg-sdk.mjs')).href);
	const rustWasm = await initPackJPG();
	const cppWasm = await initEmscriptenBaseline();

	assert.equal(rustWasm.version(), cppWasm.version(), 'WASM version mismatch');

	const inputs = collectTestInputs();
	assert.ok(inputs.length >= 60, `Expected >=60 inputs, got ${inputs.length}`);

	let checked = 0;
	for (const item of inputs) {
		// 1. Strict
		let rsRes = null;
		let rsErr = null;
		try {
			rsRes = rustWasm.convert(item.bytes, { discardMeta: false, errTol: 1 });
		} catch (e) {
			rsErr = e;
		}
		let cppRes = null;
		let cppErr = null;
		try {
			cppRes = cppWasm.convert(item.bytes, { discardMeta: false, errTol: 1 });
		} catch (e) {
			cppErr = e;
		}
		assert.equal(Boolean(rsRes), Boolean(cppRes), `${item.name} [strict]: ok mismatch (rsErr=${rsErr}, cppErr=${cppErr})`);
		if (rsRes) {
			assert.equal(sha256(rsRes), sha256(cppRes), `${item.name} [strict]: PJG SHA-256 mismatch`);
			const rsRt = rustWasm.convert(rsRes, { discardMeta: false, errTol: 1 });
			const cppRt = cppWasm.convert(cppRes, { discardMeta: false, errTol: 1 });
			assert.equal(sha256(rsRt), sha256(item.bytes), `${item.name}: rust roundtrip mismatch`);
			assert.equal(sha256(cppRt), sha256(item.bytes), `${item.name}: emscripten roundtrip mismatch`);
		}

		// 2. Discard-meta for valid items
		if (item.valid) {
			const rsDm = rustWasm.convert(item.bytes, { discardMeta: true, errTol: 1 });
			const cppDm = cppWasm.convert(item.bytes, { discardMeta: true, errTol: 1 });
			assert.equal(sha256(rsDm), sha256(cppDm), `${item.name} [discardMeta]: PJG SHA-256 mismatch`);
		}

		// 3. Permissive check for permissive_only & negative
		if (item.tryPermissive) {
			let rsOk = false;
			let rsOut = null;
			try {
				rsOut = rustWasm.convert(item.bytes, { errTol: 2 });
				rsOk = true;
			} catch {}
			let cppOk = false;
			let cppOut = null;
			try {
				cppOut = cppWasm.convert(item.bytes, { errTol: 2 });
				cppOk = true;
			} catch {}
			assert.equal(rsOk, cppOk, `${item.name} [permissive]: ok mismatch`);
			if (rsOk) {
				assert.equal(sha256(rsOut), sha256(cppOut), `${item.name} [permissive]: byte mismatch`);
			}
		}

		checked++;
	}

	console.log(`verify_wasm_equiv PASSED: ${checked} corpus/synthetic/negative inputs 100% byte-identical between Rust wasm-bindgen and Emscripten`);
}

main().catch((err) => {
	console.error(err);
	process.exitCode = 1;
});
