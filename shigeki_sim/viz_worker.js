// Web Worker for the static viewer site: one instance of the Rust engine compiled to WebAssembly
// (engine/src/lib.rs, `mod wasm`). Messages: {id, req} -> {id, ok, out | err}; req/out are the native binary's
// JSON request and answer.
const enc = new TextEncoder(), dec = new TextDecoder();
const module = fetch("engine.wasm").then((r) => {
  if (!r.ok) throw new Error(`engine.wasm: ${r.status} ${r.statusText}`);
  return r.arrayBuffer();
}).then((b) => WebAssembly.compile(b));
let ex = null;

async function engine() {
  if (!ex) ex = (await WebAssembly.instantiate(await module, {})).exports;
  return ex;
}

function call(ex, req) {
  const data = enc.encode(JSON.stringify(req));
  const p = ex.alloc(data.length);
  new Uint8Array(ex.memory.buffer, p, data.length).set(data);
  const n = ex.run(p, data.length);
  const q = ex.out_ptr();
  return JSON.parse(dec.decode(new Uint8Array(ex.memory.buffer, q, n)));
}

onmessage = async (e) => {
  const { id, req } = e.data;
  try {
    postMessage({ id, ok: true, out: call(await engine(), req) });
  } catch (err) {
    ex = null; // an engine panic aborts (a WebAssembly trap): start a fresh instance next time
    postMessage({ id, ok: false, err: `engine error: ${err && err.message ? err.message : err}` });
  }
};
