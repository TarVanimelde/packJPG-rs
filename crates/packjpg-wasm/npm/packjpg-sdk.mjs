import initWasm, {
	compress as wasmCompress,
	convert as wasmConvert,
	decompress as wasmDecompress,
	probe_format as wasmProbeFormat,
	version as wasmVersion,
} from './packjpg.js';

function isArrayBuffer(value) {
	return (
		value instanceof ArrayBuffer ||
		Object.prototype.toString.call(value) === '[object ArrayBuffer]'
	);
}

function assertAttachedView(view) {
	if (view.buffer?.detached) {
		throw new TypeError('Input ArrayBuffer has been detached');
	}
	// ES2024 ValidateTypedArray / DataView.prototype.byteLength catches detached and shrunk-resizable OOB views.
	if (typeof view.slice === 'function') {
		view.slice(0, 0);
	} else {
		void view.byteLength;
	}
	return view;
}

function toUint8View(input) {
	if (input instanceof Uint8Array) {
		return assertAttachedView(input);
	}
	if (isArrayBuffer(input)) {
		return assertAttachedView(new Uint8Array(input));
	}
	if (ArrayBuffer.isView(input)) {
		assertAttachedView(input);
		return new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
	}
	throw new TypeError('Expected Uint8Array, ArrayBuffer, or ArrayBufferView');
}

function parseConvertOptions(options = {}) {
	const rawDiscard = options?.discardMeta;
	if (rawDiscard !== undefined && typeof rawDiscard !== 'boolean') {
		throw new TypeError('options.discardMeta must be a boolean');
	}
	const discardMeta = rawDiscard ?? false;
	const errTol = options?.errTol === undefined ? 1 : options.errTol;
	if (errTol !== 1 && errTol !== 2) {
		throw new RangeError('options.errTol must be 1 or 2');
	}
	return { discardMeta, errTol };
}

function isNodeLocalTarget(target) {
	if (target instanceof URL) {
		return target.protocol === 'file:';
	}
	if (typeof target !== 'string') {
		return false;
	}
	if (/^file:/i.test(target) || /^[a-zA-Z]:[\\/]/.test(target)) {
		return true;
	}
	return !/^[a-zA-Z][a-zA-Z\d+\-.]*:/.test(target);
}

export async function initPackJPG(moduleOptions = {}) {
	let moduleOrPath = moduleOptions?.wasmBinary;

	if (!moduleOrPath) {
		let scriptDir = '';
		try {
			scriptDir = new URL('./', import.meta.url).href;
		} catch {
			scriptDir = '';
		}
		const target = moduleOptions?.locateFile
			? moduleOptions.locateFile('packjpg.wasm', scriptDir)
			: new URL('./packjpg.wasm', import.meta.url);

		const isNode =
			typeof process !== 'undefined' && Boolean(process.versions && process.versions.node);

		if (isNode && isNodeLocalTarget(target)) {
			const { readFile } = await import('node:fs/promises');
			const fsTarget =
				target instanceof URL
					? target
					: /^file:/i.test(target)
						? new URL(target)
						: target;
			moduleOrPath = await readFile(fsTarget);
		} else {
			moduleOrPath = target;
		}
	}

	const mod = await initWasm({ module_or_path: moduleOrPath });

	function detachSafeView(input) {
		const bytes = toUint8View(input);
		const wasmBuf = mod?.memory?.buffer;
		// copy_input may trigger memory.grow before Uint8Array.set reads from input.
		return wasmBuf && bytes.buffer === wasmBuf ? bytes.slice() : bytes;
	}

	function version() {
		return wasmVersion();
	}

	function probeFormat(input) {
		const bytes = toUint8View(input);
		return wasmProbeFormat(bytes.subarray(0, 2));
	}

	function convert(input, options = {}) {
		const bytes = detachSafeView(input);
		const { discardMeta, errTol } = parseConvertOptions(options);
		return wasmConvert(bytes, discardMeta, errTol);
	}

	function compress(jpegInput, options = {}) {
		const bytes = detachSafeView(jpegInput);
		const { discardMeta, errTol } = parseConvertOptions(options);
		return wasmCompress(bytes, discardMeta, errTol);
	}

	function decompress(pjgInput, options = {}) {
		const bytes = detachSafeView(pjgInput);
		const { discardMeta, errTol } = parseConvertOptions(options);
		return wasmDecompress(bytes, discardMeta, errTol);
	}

	return Object.freeze({
		version,
		probeFormat,
		convert,
		compress,
		decompress,
		_module: mod,
	});
}

export default initPackJPG;
