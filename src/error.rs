//! The reasons of `errors.go`, under the same names.

macro_rules! reasons {
    ($($name:ident $text:literal,)*) => {
        /// Why a module is not deployed.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Reject { $($name,)* }

        impl Reject {
            /// Every reason with the name the executor's Go error has after `Err`.
            pub const ALL: &[(Reject, &str)] = &[$((Reject::$name, stringify!($name)),)*];
        }

        impl core::fmt::Display for Reject {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str(match self { $(Reject::$name => $text,)* })
            }
        }
    };
}

impl core::error::Error for Reject {}

reasons! {
    ModuleTooLarge "module too large",
    BadMagic "bad magic",
    BadVersion "bad version",
    DuplicateSection "duplicate section",
    SectionOrder "section out of order",
    UnknownSection "unknown section",
    CustomSection "custom section",
    Truncated "truncated",
    SectionSizeMismatch "section size mismatch",
    TrailingBytes "trailing bytes",
    StartSection "start section present",
    MalformedSection "malformed section",
    MultiValueResult "multi-value result",
    FloatType "float type",
    SIMD "SIMD",
    ReferenceType "reference type",
    InvalidValType "invalid valtype",
    DisallowedImport "disallowed import",
    ImportSignature "import signature mismatch",
    TypeIndexOutOfBounds "type index out of bounds",
    TooManyTables "too many tables",
    InvalidLimits "invalid limits",
    TableTooLarge "table too large",
    TooManyMemories "too many memories",
    SharedMemory "shared memory",
    MemoryTooLarge "memory too large",
    InvalidMutability "invalid mutability",
    NonConstantInitializer "non-constant initializer",
    MissingExport "missing required export",
    FunctionIndexOutOfBounds "function index out of bounds",
    RunImported "run export is imported",
    RunSignature "run export signature mismatch",
    ReservedExport "reserved export name",
    ExportNameTooLong "export name too long",
    TooManyExports "too many exports",
    MutableGlobalExport "mutable global export",
    BulkMemory "bulk memory",
    NonConstantSegmentOffset "non-constant segment offset",
    TableIndexOutOfBounds "table index out of bounds",
    MemoryIndexOutOfBounds "memory index out of bounds",
    DataSegmentOutOfBounds "data segment out of bounds",
    ElementSegmentOutOfBounds "element segment out of bounds",
    FunctionCodeMismatch "function/code count mismatch",
    TooManyLocals "too many locals",
    TotalLocalsExceeded "total locals exceeded",
    TooManyParams "too many params",
    TotalParamsExceeded "total params exceeded",
    MalformedFunctionBody "malformed function body",
    AlignmentTooLarge "alignment exceeds access width",
    BrTableTooLarge "br_table too large",
    BrTableLabelTypes "br_table labels differ in type",
    ExceptionHandling "exception handling",
    TypedSelect "typed select",
    FloatInstruction "float instruction",
    SignExtension "sign extension",
    SaturatingConversion "saturating conversion",
    Atomics "atomics",
    UnmeteredOpcode "unmetered opcode",
    GlobalIndexOutOfBounds "global index out of bounds",
    LabelOutOfBounds "label out of bounds",
    LocalIndexOutOfBounds "local index out of bounds",
    BlockTypeIndex "block type index",
    NonCanonicalLEB128 "non-canonical LEB128",
    IntegerTooLarge "integer too large",
    TooManyTypes "too many types",
    TooManyFunctions "too many functions",
    TooManyGlobals "too many globals",
    TooManyDataSegments "too many data segments",
    TotalElementEntriesExceeded "total element entries exceeded",
    InstrumentedTooLarge "instrumented module too large",
    NotValidated "input is not a validated module",
    FrameTooLarge "frame too large",
    EngineCompile "engine refused the module",
}
