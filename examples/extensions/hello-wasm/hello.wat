(module
  ;; Host writes the JSON request at offset 1024. This fixed-size example
  ;; is enough for small calls; production extensions can grow memory.
  (memory (export "memory") 1)
  (func (export "rustcode_alloc") (param $size i32) (result i32)
    i32.const 1024)
  (func (export "rustcode_dispatch") (param $ptr i32) (param $len i32) (result i64)
    ;; Return packed (ptr << 32) | len for the JSON response at offset 256.
    i64.const 256
    i64.const 32
    i64.shl
    i64.const 40
    i64.or)
  (data (i32.const 256) "{\"ok\":true,\"result\":{\"message\":\"hello\"}}"))
