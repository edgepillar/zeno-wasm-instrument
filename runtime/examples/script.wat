;; A contract that does what its payload says: a list of operations, then the
;; blob to return. Without a payload it claims the whole deposit.
(module
  (import "env" "storage_len" (func $storage_len (param i32 i32) (result i64)))
  (import "env" "storage_read" (func $storage_read (param i32 i32 i32 i32) (result i64)))
  (import "env" "abort" (func $abort (param i32 i32 i32)))
  (memory (export "memory") 1 8)

  ;; The payload stands behind 254 bytes of the frame.
  (func (export "run") (param $at i32) (param $end i32) (result i64)
    (local $op i32) (local $len i32) (local $found i64)
    (local.set $at (i32.const 254))
    (if (i32.eq (local.get $at) (local.get $end)) (then (return (call $claim))))
    (loop $next
      (local.set $op (i32.load8_u (local.get $at)))
      (local.set $at (i32.add (local.get $at) (i32.const 1)))
      ;; 0: the rest is the blob
      (if (i32.eqz (local.get $op)) (then
        (return (i64.or
          (i64.shl (i64.extend_i32_u (local.get $at)) (i64.const 32))
          (i64.extend_i32_u (i32.sub (local.get $end) (local.get $at)))))))
      ;; 1: storage_len of a key behind its length
      (if (i32.eq (local.get $op) (i32.const 1)) (then
        (local.set $len (i32.load8_u (local.get $at)))
        (local.set $found (call $storage_len
          (i32.add (local.get $at) (i32.const 1)) (local.get $len)))
        (local.set $at (i32.add (local.get $at) (i32.add (local.get $len) (i32.const 1))))
        (br $next)))
      ;; 2: storage_read of a key behind the pointer and the length of the
      ;; buffer and its own length
      (if (i32.eq (local.get $op) (i32.const 2)) (then
        (local.set $len (i32.load8_u offset=8 (local.get $at)))
        (local.set $found (call $storage_read
          (i32.add (local.get $at) (i32.const 9)) (local.get $len)
          (i32.load (local.get $at)) (i32.load offset=4 (local.get $at))))
        (local.set $at (i32.add (local.get $at) (i32.add (local.get $len) (i32.const 9))))
        (br $next)))
      ;; 3: abort with a code, a pointer and a length
      (if (i32.eq (local.get $op) (i32.const 3)) (then
        (call $abort
          (i32.load (local.get $at))
          (i32.load offset=4 (local.get $at))
          (i32.load offset=8 (local.get $at)))))
      ;; 4: return a value
      (if (i32.eq (local.get $op) (i32.const 4)) (then
        (return (i64.load (local.get $at)))))
      ;; 5: count down
      (if (i32.eq (local.get $op) (i32.const 5)) (then
        (local.set $len (i32.load16_u (local.get $at)))
        (loop $count
          (local.set $len (i32.sub (local.get $len) (i32.const 1)))
          (br_if $count (i32.gt_s (local.get $len) (i32.const 0))))
        (local.set $at (i32.add (local.get $at) (i32.const 2)))
        (br $next)))
      ;; 6: grow the memory
      (if (i32.eq (local.get $op) (i32.const 6)) (then
        (drop (memory.grow (i32.load8_u (local.get $at))))
        (local.set $at (i32.add (local.get $at) (i32.const 1)))
        (br $next)))
      ;; 7: abort with what the last storage_read said and wrote to a buffer
      (if (i32.eq (local.get $op) (i32.const 7)) (then
        (call $abort
          (i32.wrap_i64 (local.get $found))
          (i32.load (local.get $at))
          (select (i32.wrap_i64 (local.get $found)) (i32.const 0)
            (i64.gt_s (local.get $found) (i64.const 0)))))))
    unreachable)

  ;; Writes the effects of a contract that only claims, at 1024: a version, the
  ;; index of the input, four empty lists and the amount of the deposit.
  (func $claim (result i64)
    (i32.store8 (i32.const 1025) (i32.const 1))
    (i64.store (i32.const 1026) (i64.load (i32.const 178)))
    (i64.store (i32.const 1050) (i64.load (i32.const 218)))
    (i64.store (i32.const 1058) (i64.load (i32.const 226)))
    (i64.store (i32.const 1066) (i64.load (i32.const 234)))
    (i64.store (i32.const 1074) (i64.load (i32.const 242)))
    (i64.const 0x4000000003A)))
