// What vu/wasm.rs needs of the browser, linked into the helper by build.rs.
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
      err(`the vector units' code: ${error}`);
      return 0;
    }
  },
  rewind_wasm_remove__deps: ['$rewindWasmFree'],
  rewind_wasm_remove: (place) => {
    wasmTable.set(place, null);
    rewindWasmFree.push(place);
  },
});
