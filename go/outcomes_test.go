package wasm

// Writes the same file as `outcomes run`, from the executor's own pipeline.
// `check.sh` lays this file over plugins/wasm with `go test -overlay`, so the
// checkout stays as it is.

import (
	"encoding/binary"
	"errors"
	"os"
	"runtime"
	"strconv"
	"sync"
	"sync/atomic"
	"testing"

	"github.com/Zeno-L2/zeno-executor/plugins/wasm/internal/module"
)

const outcomeRecord = 33

// outcomeReasons holds the reasons in the order of Reject::ALL. The name is
// there so that a reason missing on one side shows in review.
var outcomeReasons = []struct {
	name string
	err  error
}{
	{"ModuleTooLarge", module.ErrModuleTooLarge},
	{"BadMagic", module.ErrBadMagic},
	{"BadVersion", module.ErrBadVersion},
	{"DuplicateSection", module.ErrDuplicateSection},
	{"SectionOrder", module.ErrSectionOrder},
	{"UnknownSection", module.ErrUnknownSection},
	{"CustomSection", module.ErrCustomSection},
	{"Truncated", module.ErrTruncated},
	{"SectionSizeMismatch", module.ErrSectionSizeMismatch},
	{"TrailingBytes", module.ErrTrailingBytes},
	{"StartSection", module.ErrStartSection},
	{"MalformedSection", module.ErrMalformedSection},
	{"MultiValueResult", module.ErrMultiValueResult},
	{"FloatType", module.ErrFloatType},
	{"SIMD", module.ErrSIMD},
	{"ReferenceType", module.ErrReferenceType},
	{"InvalidValType", module.ErrInvalidValType},
	{"DisallowedImport", module.ErrDisallowedImport},
	{"ImportSignature", module.ErrImportSignature},
	{"TypeIndexOutOfBounds", module.ErrTypeIndexOutOfBounds},
	{"TooManyTables", module.ErrTooManyTables},
	{"InvalidLimits", module.ErrInvalidLimits},
	{"TableTooLarge", module.ErrTableTooLarge},
	{"TooManyMemories", module.ErrTooManyMemories},
	{"SharedMemory", module.ErrSharedMemory},
	{"MemoryTooLarge", module.ErrMemoryTooLarge},
	{"InvalidMutability", module.ErrInvalidMutability},
	{"NonConstantInitializer", module.ErrNonConstantInitializer},
	{"MissingExport", module.ErrMissingExport},
	{"FunctionIndexOutOfBounds", module.ErrFunctionIndexOutOfBounds},
	{"RunImported", module.ErrRunImported},
	{"RunSignature", module.ErrRunSignature},
	{"ReservedExport", module.ErrReservedExport},
	{"ExportNameTooLong", module.ErrExportNameTooLong},
	{"TooManyExports", module.ErrTooManyExports},
	{"MutableGlobalExport", module.ErrMutableGlobalExport},
	{"BulkMemory", module.ErrBulkMemory},
	{"NonConstantSegmentOffset", module.ErrNonConstantSegmentOffset},
	{"TableIndexOutOfBounds", module.ErrTableIndexOutOfBounds},
	{"MemoryIndexOutOfBounds", module.ErrMemoryIndexOutOfBounds},
	{"DataSegmentOutOfBounds", module.ErrDataSegmentOutOfBounds},
	{"ElementSegmentOutOfBounds", module.ErrElementSegmentOutOfBounds},
	{"FunctionCodeMismatch", module.ErrFunctionCodeMismatch},
	{"TooManyLocals", module.ErrTooManyLocals},
	{"TotalLocalsExceeded", module.ErrTotalLocalsExceeded},
	{"TooManyParams", module.ErrTooManyParams},
	{"TotalParamsExceeded", module.ErrTotalParamsExceeded},
	{"MalformedFunctionBody", module.ErrMalformedFunctionBody},
	{"AlignmentTooLarge", module.ErrAlignmentTooLarge},
	{"BrTableTooLarge", module.ErrBrTableTooLarge},
	{"BrTableLabelTypes", module.ErrBrTableLabelTypes},
	{"ExceptionHandling", module.ErrExceptionHandling},
	{"TypedSelect", module.ErrTypedSelect},
	{"FloatInstruction", module.ErrFloatInstruction},
	{"SignExtension", module.ErrSignExtension},
	{"SaturatingConversion", module.ErrSaturatingConversion},
	{"Atomics", module.ErrAtomics},
	{"UnmeteredOpcode", module.ErrUnmeteredOpcode},
	{"GlobalIndexOutOfBounds", module.ErrGlobalIndexOutOfBounds},
	{"LabelOutOfBounds", module.ErrLabelOutOfBounds},
	{"LocalIndexOutOfBounds", module.ErrLocalIndexOutOfBounds},
	{"BlockTypeIndex", module.ErrBlockTypeIndex},
	{"NonCanonicalLEB128", module.ErrNonCanonicalLEB128},
	{"IntegerTooLarge", module.ErrIntegerTooLarge},
	{"TooManyTypes", module.ErrTooManyTypes},
	{"TooManyFunctions", module.ErrTooManyFunctions},
	{"TooManyGlobals", module.ErrTooManyGlobals},
	{"TooManyDataSegments", module.ErrTooManyDataSegments},
	{"TotalElementEntriesExceeded", module.ErrTotalElementEntriesExceeded},
	{"InstrumentedTooLarge", module.ErrInstrumentedTooLarge},
	{"NotValidated", module.ErrNotValidated},
	{"FrameTooLarge", module.ErrFrameTooLarge},
	{"EngineCompile", ErrEngineCompile},
}

// outcomeRandom is SplitMix64, as in examples/corpus/mod.rs.
type outcomeRandom uint64

func (r *outcomeRandom) next() uint64 {
	*r += 0x9E3779B97F4A7C15
	z := uint64(*r)
	z = (z ^ (z >> 30)) * 0xBF58476D1CE4E5B9
	z = (z ^ (z >> 27)) * 0x94D049BB133111EB
	return z ^ (z >> 31)
}

func outcomeModule(bases [][]byte, index int) []byte {
	if index < len(bases) {
		return bases[index]
	}
	random := outcomeRandom(index)
	wasm := append([]byte(nil), bases[random.next()%uint64(len(bases))]...)
	for n := 1 + random.next()%3; n > 0; n-- {
		at := random.next() % uint64(len(wasm))
		wasm[at] = byte(random.next())
	}
	return wasm
}

func TestOutcomes(t *testing.T) {
	file, err := os.ReadFile(os.Getenv("OUTCOMES_BASES"))
	if err != nil {
		t.Fatal(err)
	}
	mutants, err := strconv.Atoi(os.Getenv("OUTCOMES_MUTANTS"))
	if err != nil {
		t.Fatal(err)
	}
	var bases [][]byte
	for len(file) > 0 {
		n := int(binary.BigEndian.Uint32(file))
		bases = append(bases, file[4:4+n])
		file = file[4+n:]
	}

	total := len(bases) + mutants
	records := make([]byte, total*outcomeRecord)
	var next atomic.Int64
	var wg sync.WaitGroup
	for range runtime.NumCPU() {
		wg.Go(func() {
			for {
				index := int(next.Add(1)) - 1
				if index >= total {
					return
				}
				record := records[index*outcomeRecord:][:outcomeRecord]
				_, hash, err := deriveModuleErr(outcomeModule(bases, index))
				if err == nil {
					copy(record[1:], hash[:])
					continue
				}
				// 255 is a reason this list does not have, a panic of the engine included.
				record[0] = 255
				for i, reason := range outcomeReasons {
					if errors.Is(err, reason.err) {
						record[0] = byte(i + 1)
						break
					}
				}
			}
		})
	}
	wg.Wait()
	if err := os.WriteFile(os.Getenv("OUTCOMES_FILE"), records, 0o600); err != nil {
		t.Fatal(err)
	}
}
