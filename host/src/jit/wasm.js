// What jit/wasm.rs needs of the browser, linked into the helper by build.rs.
addToLibrary({
  $rewindWasmFree: [],
  rewind_wasm_install__deps: ['$rewindWasmFree'],
  rewind_wasm_install: (bytes, length) => {
    try {
      // A copy: the memory is shared, which a module's bytes can't be.
      const module = new WebAssembly.Module(HEAPU8.slice(bytes, bytes + length));
      const { f } = new WebAssembly.Instance(module, { e: { m: wasmMemory, t: wasmTable } }).exports;
      const place = rewindWasmFree.pop() ?? wasmTable.grow(1);
      wasmTable.set(place, f);
      return place;
    } catch (error) {
      err(`written code: ${error}`);
      return 0;
    }
  },
  // A module of one function that only calls itself in its stead (return_call, opcode 0x12).
  rewind_wasm_has_tail_calls: () =>
    WebAssembly.validate(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0, 1, 4, 1, 96, 0, 0, 3, 2, 1, 0, 10, 6, 1, 4, 0, 18, 0, 11])),
  rewind_wasm_remove__deps: ['$rewindWasmFree'],
  rewind_wasm_remove: (place) => {
    wasmTable.set(place, null);
    rewindWasmFree.push(place);
  },
});
