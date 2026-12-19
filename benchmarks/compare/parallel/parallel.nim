# parallel.nim — CPU-bound fan-out: 8 threads each run the same walk.
# Prints exactly one stdout line "RESULT=<int>".
const
  START = 27'i32
  ITERS = 1_700_000_000'i32
  CHUNKS = 8

proc chunk(res: ptr int64) {.thread.} =
  var start = START
  var n = ITERS
  var steps = 0'i64
  while n != 0:
    let next =
      if start == 1: 27'i32
      elif start mod 2 == 0: start div 2
      else: 3 * start + 1
    steps += start.int64
    start = next
    dec n
  res[] = steps

proc main() =
  var results: array[CHUNKS, int64]
  var threads: array[CHUNKS, Thread[ptr int64]]
  for i in 0 ..< CHUNKS:
    createThread(threads[i], chunk, addr results[i])
  joinThreads(threads)
  var sum = 0'i64
  for r in results:
    sum += r
  echo "RESULT=", sum

main()
