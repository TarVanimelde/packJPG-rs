import initWasm, {
	compress as wasmCompress,
	convert as wasmConvert,
	decompress as wasmDecompress,
	probe_format as wasmProbeFormat,
	version as wasmVersion,
} from './packjpg.js';

const arrayBufferByteLength = Object.getOwnPropertyDescriptor(
	ArrayBuffer.prototype,
	'byteLength',
)?.get;
const arrayBufferDetached = Object.getOwnPropertyDescriptor(
	ArrayBuffer.prototype,
	'detached',
)?.get;
const dataViewProto = DataView.prototype;
const dataViewBuffer = Object.getOwnPropertyDescriptor(dataViewProto, 'buffer')?.get;
const dataViewByteOffset = Object.getOwnPropertyDescriptor(dataViewProto, 'byteOffset')?.get;
const dataViewByteLength = Object.getOwnPropertyDescriptor(dataViewProto, 'byteLength')?.get;
const typedArrayProto = Object.getPrototypeOf(Uint8Array.prototype);
const typedArrayBuffer = Object.getOwnPropertyDescriptor(typedArrayProto, 'buffer')?.get;
const typedArrayByteOffset = Object.getOwnPropertyDescriptor(typedArrayProto, 'byteOffset')?.get;
const typedArrayByteLength = Object.getOwnPropertyDescriptor(typedArrayProto, 'byteLength')?.get;
const typedArraySlice = Uint8Array.prototype.slice;

function isArrayBuffer(value) {
	if (!arrayBufferByteLength || typeof value !== 'object' || value === null) {
		return false;
	}
	try {
		arrayBufferByteLength.call(value);
		return true;
	} catch {
		return false;
	}
}

function isDataView(value) {
	if (!dataViewBuffer || typeof value !== 'object' || value === null) {
		return false;
	}
	try {
		dataViewBuffer.call(value);
		return true;
	} catch {
		return false;
	}
}

function isTypedArray(value) {
	if (!typedArrayBuffer || typeof value !== 'object' || value === null) {
		return false;
	}
	try {
		typedArrayBuffer.call(value);
		return true;
	} catch {
		return false;
	}
}

function assertAttachedArrayBuffer(buf) {
	if (isArrayBuffer(buf) && arrayBufferDetached?.call(buf)) {
		throw new TypeError('Input ArrayBuffer has been detached');
	}
}

function assertAttachedTypedArray(view) {
	const buf = typedArrayBuffer.call(view);
	assertAttachedArrayBuffer(buf);
	// ES2024 %TypedArray%.prototype.slice runs ValidateTypedArray, catching detached and shrunk-RAB OOB views
	// even on Node.js Buffer (whose slice() does not copy) or subclasses overriding slice().
	typedArraySlice.call(view, 0, 0);
	return view;
}

function toUint8View(input) {
	if (isArrayBuffer(input)) {
		assertAttachedArrayBuffer(input);
		return new Uint8Array(input);
	}
	if (isTypedArray(input)) {
		assertAttachedTypedArray(input);
		if (Object.getPrototypeOf(input) === Uint8Array.prototype) {
			return input;
		}
		return new Uint8Array(
			typedArrayBuffer.call(input),
			typedArrayByteOffset.call(input),
			typedArrayByteLength.call(input),
		);
	}
	if (isDataView(input)) {
		const buf = dataViewBuffer.call(input);
		assertAttachedArrayBuffer(buf);
		// DataView.prototype.byteLength catches detached and shrunk-RAB OOB views.
		const len = dataViewByteLength.call(input);
		const off = dataViewByteOffset.call(input);
		return new Uint8Array(buf, off, len);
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
	if (target.startsWith('//')) {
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
		// Copy into a brand-new Uint8Array so Buffer/subclass slice() or Symbol.species cannot alias wasm memory.
		if (wasmBuf && typedArrayBuffer.call(bytes) === wasmBuf) {
			const copy = new Uint8Array(typedArrayByteLength.call(bytes));
			copy.set(bytes);
			return copy;
		}
		return bytes;
	}

	function version() {
		return wasmVersion();
	}

	function probeFormat(input) {
		const bytes = toUint8View(input);
		return wasmProbeFormat(
			new Uint8Array(
				typedArrayBuffer.call(bytes),
				typedArrayByteOffset.call(bytes),
				Math.min(2, typedArrayByteLength.call(bytes)),
			),
		);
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
