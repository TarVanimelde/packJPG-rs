import initWasm, {
	compress as wasmCompress,
	convert as wasmConvert,
	decompress as wasmDecompress,
	probe_format as wasmProbeFormat,
	version as wasmVersion,
} from './packjpg.js';

function toUint8View(input) {
	if (input instanceof Uint8Array) {
		return input;
	}
	if (input instanceof ArrayBuffer) {
		return new Uint8Array(input);
	}
	if (ArrayBuffer.isView(input)) {
		return new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
	}
	throw new TypeError('Expected Uint8Array, ArrayBuffer, or ArrayBufferView');
}

function parseConvertOptions(options = {}) {
	const discardMeta = Boolean(options?.discardMeta);
	const errTol = options?.errTol === undefined ? 1 : Number(options.errTol);
	if (!Number.isInteger(errTol) || (errTol !== 1 && errTol !== 2)) {
		throw new RangeError('options.errTol must be 1 or 2');
	}
	return { discardMeta, errTol };
}

export async function initPackJPG(moduleOptions = {}) {
	const scriptDir = new URL('./', import.meta.url).href;
	let moduleOrPath = moduleOptions?.wasmBinary;

	if (!moduleOrPath) {
		const target = moduleOptions?.locateFile
			? moduleOptions.locateFile('packjpg.wasm', scriptDir)
			: new URL('./packjpg.wasm', import.meta.url);

		const isNode =
			typeof process !== 'undefined' && Boolean(process.versions && process.versions.node);
		const isHttpUrl =
			typeof target === 'string' &&
			(target.startsWith('http://') || target.startsWith('https://'));

		if (isNode && !isHttpUrl) {
			const { readFile } = await import('node:fs/promises');
			const fsTarget =
				target instanceof URL
					? target
					: target.startsWith('file://')
						? new URL(target)
						: target;
			moduleOrPath = await readFile(fsTarget);
		} else {
			moduleOrPath = target;
		}
	}

	const mod = await initWasm({ module_or_path: moduleOrPath });

	function version() {
		return wasmVersion();
	}

	function probeFormat(input) {
		const bytes = toUint8View(input);
		return wasmProbeFormat(bytes.subarray(0, 2));
	}

	function convert(input, options = {}) {
		const bytes = toUint8View(input);
		const { discardMeta, errTol } = parseConvertOptions(options);
		return wasmConvert(bytes, discardMeta, errTol);
	}

	function compress(jpegInput, options = {}) {
		const bytes = toUint8View(jpegInput);
		const { discardMeta, errTol } = parseConvertOptions(options);
		return wasmCompress(bytes, discardMeta, errTol);
	}

	function decompress(pjgInput, options = {}) {
		const bytes = toUint8View(pjgInput);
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
