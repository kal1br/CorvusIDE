//! Minimal built-in PHP symbols used for completion, hover and signature help.
//!
//! The table is intentionally small and easy to extend: it only covers frequent
//! stdlib functions/classes plus a few constants.

#[derive(Clone, Copy, Debug)]
pub struct BuiltinFunction {
    pub name: &'static str,
    pub params: &'static [&'static str],
    pub ret: &'static str,
    pub doc: &'static str,
}

impl BuiltinFunction {
    pub fn signature(&self) -> String {
        format!("{}({}): {}", self.name, self.params.join(", "), self.ret)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct BuiltinClass {
    pub name: &'static str,
    pub doc: &'static str,
    pub methods: &'static [BuiltinFunction],
    pub constants: &'static [(&'static str, &'static str)],
}

pub const FUNCTIONS: &[BuiltinFunction] = &[
    BuiltinFunction {
        name: "strlen",
        params: &["string $string"],
        ret: "int",
        doc: "Returns the length of a string in bytes.",
    },
    BuiltinFunction {
        name: "substr",
        params: &["string $string", "int $offset", "?int $length = null"],
        ret: "string",
        doc: "Returns part of a string.",
    },
    BuiltinFunction {
        name: "strpos",
        params: &["string $haystack", "string $needle", "int $offset = 0"],
        ret: "int|false",
        doc: "Find the numeric position of the first occurrence of needle in haystack.",
    },
    BuiltinFunction {
        name: "str_contains",
        params: &["string $haystack", "string $needle"],
        ret: "bool",
        doc: "Determine if a string contains a given substring.",
    },
    BuiltinFunction {
        name: "str_starts_with",
        params: &["string $haystack", "string $needle"],
        ret: "bool",
        doc: "Checks if a string starts with a given substring.",
    },
    BuiltinFunction {
        name: "str_ends_with",
        params: &["string $haystack", "string $needle"],
        ret: "bool",
        doc: "Checks if a string ends with a given substring.",
    },
    BuiltinFunction {
        name: "str_replace",
        params: &[
            "array|string $search",
            "array|string $replace",
            "array|string $subject",
            "?int &$count = null",
        ],
        ret: "array|string",
        doc: "Replace all occurrences of the search string with the replacement string.",
    },
    BuiltinFunction {
        name: "strtolower",
        params: &["string $string"],
        ret: "string",
        doc: "Make a string lowercase.",
    },
    BuiltinFunction {
        name: "strtoupper",
        params: &["string $string"],
        ret: "string",
        doc: "Make a string uppercase.",
    },
    BuiltinFunction {
        name: "trim",
        params: &[
            "string $string",
            "string $characters = \" \\n\\r\\t\\v\\0\\x0B\"",
        ],
        ret: "string",
        doc: "Strip whitespace (or other characters) from the beginning and end of a string.",
    },
    BuiltinFunction {
        name: "ltrim",
        params: &[
            "string $string",
            "string $characters = \" \\n\\r\\t\\v\\0\\x0B\"",
        ],
        ret: "string",
        doc: "Strip whitespace from the beginning of a string.",
    },
    BuiltinFunction {
        name: "rtrim",
        params: &[
            "string $string",
            "string $characters = \" \\n\\r\\t\\v\\0\\x0B\"",
        ],
        ret: "string",
        doc: "Strip whitespace from the end of a string.",
    },
    BuiltinFunction {
        name: "explode",
        params: &[
            "string $separator",
            "string $string",
            "int $limit = PHP_INT_MAX",
        ],
        ret: "array",
        doc: "Split a string by a string.",
    },
    BuiltinFunction {
        name: "implode",
        params: &["array|string $separator", "?array $array = null"],
        ret: "string",
        doc: "Join array elements with a string.",
    },
    BuiltinFunction {
        name: "sprintf",
        params: &["string $format", "mixed ...$values"],
        ret: "string",
        doc: "Returns a formatted string.",
    },
    BuiltinFunction {
        name: "printf",
        params: &["string $format", "mixed ...$values"],
        ret: "int",
        doc: "Output a formatted string.",
    },
    BuiltinFunction {
        name: "count",
        params: &["Countable|array $value", "int $mode = COUNT_NORMAL"],
        ret: "int",
        doc: "Counts all elements in an array or in a Countable object.",
    },
    BuiltinFunction {
        name: "array_map",
        params: &["?callable $callback", "array $array", "array ...$arrays"],
        ret: "array",
        doc: "Applies the callback to the elements of the given arrays.",
    },
    BuiltinFunction {
        name: "array_filter",
        params: &[
            "array $array",
            "?callable $callback = null",
            "int $mode = 0",
        ],
        ret: "array",
        doc: "Filters elements of an array using a callback function.",
    },
    BuiltinFunction {
        name: "array_reduce",
        params: &[
            "array $array",
            "callable $callback",
            "mixed $initial = null",
        ],
        ret: "mixed",
        doc: "Iteratively reduce the array to a single value using a callback function.",
    },
    BuiltinFunction {
        name: "array_keys",
        params: &[
            "array $array",
            "mixed $filter_value = null",
            "bool $strict = false",
        ],
        ret: "array",
        doc: "Return all the keys or a subset of the keys of an array.",
    },
    BuiltinFunction {
        name: "array_values",
        params: &["array $array"],
        ret: "array",
        doc: "Return all the values of an array.",
    },
    BuiltinFunction {
        name: "array_merge",
        params: &["array ...$arrays"],
        ret: "array",
        doc: "Merges the elements of one or more arrays together.",
    },
    BuiltinFunction {
        name: "array_push",
        params: &["array &$array", "mixed ...$values"],
        ret: "int",
        doc: "Push one or more elements onto the end of array.",
    },
    BuiltinFunction {
        name: "array_pop",
        params: &["array &$array"],
        ret: "mixed",
        doc: "Pop the element off the end of array.",
    },
    BuiltinFunction {
        name: "array_shift",
        params: &["array &$array"],
        ret: "mixed",
        doc: "Shift an element off the beginning of array.",
    },
    BuiltinFunction {
        name: "array_unshift",
        params: &["array &$array", "mixed ...$values"],
        ret: "int",
        doc: "Prepend one or more elements to the beginning of an array.",
    },
    BuiltinFunction {
        name: "array_slice",
        params: &[
            "array $array",
            "int $offset",
            "?int $length = null",
            "bool $preserve_keys = false",
        ],
        ret: "array",
        doc: "Extract a slice of the array.",
    },
    BuiltinFunction {
        name: "array_search",
        params: &["mixed $needle", "array $haystack", "bool $strict = false"],
        ret: "int|string|false",
        doc: "Searches the array for a given value and returns the first corresponding key.",
    },
    BuiltinFunction {
        name: "array_key_exists",
        params: &["string|int $key", "array $array"],
        ret: "bool",
        doc: "Checks if the given key or index exists in the array.",
    },
    BuiltinFunction {
        name: "in_array",
        params: &["mixed $needle", "array $haystack", "bool $strict = false"],
        ret: "bool",
        doc: "Checks if a value exists in an array.",
    },
    BuiltinFunction {
        name: "array_unique",
        params: &["array $array", "int $flags = SORT_STRING"],
        ret: "array",
        doc: "Removes duplicate values from an array.",
    },
    BuiltinFunction {
        name: "array_flip",
        params: &["array $array"],
        ret: "array",
        doc: "Exchanges all keys with their associated values in an array.",
    },
    BuiltinFunction {
        name: "array_combine",
        params: &["array $keys", "array $values"],
        ret: "array",
        doc: "Creates an array by using one array for keys and another for its values.",
    },
    BuiltinFunction {
        name: "array_reverse",
        params: &["array $array", "bool $preserve_keys = false"],
        ret: "array",
        doc: "Return an array with elements in reverse order.",
    },
    BuiltinFunction {
        name: "sort",
        params: &["array &$array", "int $flags = SORT_REGULAR"],
        ret: "bool",
        doc: "Sort an array in ascending order.",
    },
    BuiltinFunction {
        name: "usort",
        params: &["array &$array", "callable $callback"],
        ret: "bool",
        doc: "Sort an array by values using a user-defined comparison function.",
    },
    BuiltinFunction {
        name: "range",
        params: &[
            "string|int|float $start",
            "string|int|float $end",
            "int|float $step = 1",
        ],
        ret: "array",
        doc: "Create an array containing a range of elements.",
    },
    BuiltinFunction {
        name: "compact",
        params: &["array|string $var_name", "array|string ...$var_names"],
        ret: "array",
        doc: "Create array containing variables and their values.",
    },
    BuiltinFunction {
        name: "is_string",
        params: &["mixed $value"],
        ret: "bool",
        doc: "Find whether the type of a variable is string.",
    },
    BuiltinFunction {
        name: "is_int",
        params: &["mixed $value"],
        ret: "bool",
        doc: "Find whether the type of a variable is integer.",
    },
    BuiltinFunction {
        name: "is_float",
        params: &["mixed $value"],
        ret: "bool",
        doc: "Find whether the type of a variable is float.",
    },
    BuiltinFunction {
        name: "is_bool",
        params: &["mixed $value"],
        ret: "bool",
        doc: "Find whether the type of a variable is bool.",
    },
    BuiltinFunction {
        name: "is_array",
        params: &["mixed $value"],
        ret: "bool",
        doc: "Find whether the type of a variable is array.",
    },
    BuiltinFunction {
        name: "is_object",
        params: &["mixed $value"],
        ret: "bool",
        doc: "Find whether the type of a variable is object.",
    },
    BuiltinFunction {
        name: "is_null",
        params: &["mixed $value"],
        ret: "bool",
        doc: "Find whether the type of a variable is null.",
    },
    BuiltinFunction {
        name: "is_numeric",
        params: &["mixed $value"],
        ret: "bool",
        doc: "Find whether a variable is a number or a numeric string.",
    },
    BuiltinFunction {
        name: "is_callable",
        params: &[
            "mixed $value",
            "bool $syntax_only = false",
            "string &$callable_name = null",
        ],
        ret: "bool",
        doc: "Verify that the contents of a variable can be called as a function.",
    },
    BuiltinFunction {
        name: "json_encode",
        params: &["mixed $value", "int $flags = 0", "int $depth = 512"],
        ret: "string|false",
        doc: "Returns the JSON representation of a value.",
    },
    BuiltinFunction {
        name: "json_decode",
        params: &[
            "string $json",
            "?bool $associative = null",
            "int $depth = 512",
            "int $flags = 0",
        ],
        ret: "mixed",
        doc: "Decodes a JSON string.",
    },
    BuiltinFunction {
        name: "var_dump",
        params: &["mixed ...$values"],
        ret: "void",
        doc: "Dumps information about a variable.",
    },
    BuiltinFunction {
        name: "print_r",
        params: &["mixed $value", "bool $return = false"],
        ret: "string|bool",
        doc: "Prints human-readable information about a variable.",
    },
    BuiltinFunction {
        name: "var_export",
        params: &["mixed $value", "bool $return = false"],
        ret: "?string",
        doc: "Outputs or returns a parsable string representation of a variable.",
    },
    BuiltinFunction {
        name: "file_get_contents",
        params: &[
            "string $filename",
            "bool $use_include_path = false",
            "?resource $context = null",
            "int $offset = 0",
            "?int $length = null",
        ],
        ret: "string|false",
        doc: "Reads entire file into a string.",
    },
    BuiltinFunction {
        name: "file_put_contents",
        params: &[
            "string $filename",
            "mixed $data",
            "int $flags = 0",
            "?resource $context = null",
        ],
        ret: "int|false",
        doc: "Write data to a file.",
    },
    BuiltinFunction {
        name: "file_exists",
        params: &["string $filename"],
        ret: "bool",
        doc: "Checks whether a file or directory exists.",
    },
    BuiltinFunction {
        name: "mkdir",
        params: &[
            "string $directory",
            "int $permissions = 0777",
            "bool $recursive = false",
            "?resource $context = null",
        ],
        ret: "bool",
        doc: "Makes directory.",
    },
    BuiltinFunction {
        name: "fopen",
        params: &[
            "string $filename",
            "string $mode",
            "bool $use_include_path = false",
            "?resource $context = null",
        ],
        ret: "resource|false",
        doc: "Opens file or URL.",
    },
    BuiltinFunction {
        name: "fclose",
        params: &["resource $stream"],
        ret: "bool",
        doc: "Closes an open file pointer.",
    },
    BuiltinFunction {
        name: "fgets",
        params: &["resource $stream", "?int $length = null"],
        ret: "string|false",
        doc: "Gets line from file pointer.",
    },
    BuiltinFunction {
        name: "fwrite",
        params: &["resource $stream", "string $data", "?int $length = null"],
        ret: "int|false",
        doc: "Binary-safe file write.",
    },
    BuiltinFunction {
        name: "preg_match",
        params: &[
            "string $pattern",
            "string $subject",
            "array &$matches = null",
            "int $flags = 0",
            "int $offset = 0",
        ],
        ret: "int|false",
        doc: "Perform a regular expression match.",
    },
    BuiltinFunction {
        name: "preg_replace",
        params: &[
            "string|array $pattern",
            "string|array $replacement",
            "string|array $subject",
            "int $limit = -1",
            "int &$count = null",
        ],
        ret: "string|array|null",
        doc: "Perform a regular expression search and replace.",
    },
    BuiltinFunction {
        name: "preg_split",
        params: &[
            "string $pattern",
            "string $subject",
            "int $limit = -1",
            "int $flags = 0",
        ],
        ret: "array|false",
        doc: "Split string by a regular expression.",
    },
    BuiltinFunction {
        name: "min",
        params: &["mixed $value", "mixed ...$values"],
        ret: "mixed",
        doc: "Find lowest value.",
    },
    BuiltinFunction {
        name: "max",
        params: &["mixed $value", "mixed ...$values"],
        ret: "mixed",
        doc: "Find highest value.",
    },
    BuiltinFunction {
        name: "abs",
        params: &["int|float $num"],
        ret: "int|float",
        doc: "Absolute value.",
    },
    BuiltinFunction {
        name: "round",
        params: &[
            "int|float $num",
            "int $precision = 0",
            "int $mode = PHP_ROUND_HALF_UP",
        ],
        ret: "float",
        doc: "Rounds a float.",
    },
    BuiltinFunction {
        name: "floor",
        params: &["int|float $num"],
        ret: "float",
        doc: "Round fractions down.",
    },
    BuiltinFunction {
        name: "ceil",
        params: &["int|float $num"],
        ret: "float",
        doc: "Round fractions up.",
    },
    BuiltinFunction {
        name: "rand",
        params: &["int $min = 0", "int $max = PHP_INT_MAX"],
        ret: "int",
        doc: "Generate a random integer.",
    },
    BuiltinFunction {
        name: "mt_rand",
        params: &["int $min = 0", "int $max = PHP_INT_MAX"],
        ret: "int",
        doc: "Generate a random value via the Mersenne Twister Random Number Generator.",
    },
    BuiltinFunction {
        name: "time",
        params: &[],
        ret: "int",
        doc: "Return current Unix timestamp.",
    },
    BuiltinFunction {
        name: "date",
        params: &["string $format", "?int $timestamp = null"],
        ret: "string",
        doc: "Format a local time/date.",
    },
    BuiltinFunction {
        name: "strtotime",
        params: &["string $datetime", "?int $baseTimestamp = null"],
        ret: "int|false",
        doc: "Parse about any English textual datetime description into a Unix timestamp.",
    },
    BuiltinFunction {
        name: "htmlspecialchars",
        params: &[
            "string $string",
            "int $flags = ENT_QUOTES | ENT_SUBSTITUTE | ENT_HTML401",
            "?string $encoding = null",
            "bool $double_encode = true",
        ],
        ret: "string",
        doc: "Convert special characters to HTML entities.",
    },
    BuiltinFunction {
        name: "nl2br",
        params: &["string $string", "bool $use_xhtml = true"],
        ret: "string",
        doc: "Inserts HTML line breaks before all newlines in a string.",
    },
    BuiltinFunction {
        name: "urlencode",
        params: &["string $string"],
        ret: "string",
        doc: "URL-encodes string.",
    },
    BuiltinFunction {
        name: "urldecode",
        params: &["string $string"],
        ret: "string",
        doc: "Decodes URL-encoded string.",
    },
    BuiltinFunction {
        name: "base64_encode",
        params: &["string $string"],
        ret: "string",
        doc: "Encodes data with MIME base64.",
    },
    BuiltinFunction {
        name: "base64_decode",
        params: &["string $string", "bool $strict = false"],
        ret: "string|false",
        doc: "Decodes data encoded with MIME base64.",
    },
    BuiltinFunction {
        name: "md5",
        params: &["string $string", "bool $binary = false"],
        ret: "string",
        doc: "Calculate the md5 hash of a string.",
    },
    BuiltinFunction {
        name: "sha1",
        params: &["string $string", "bool $binary = false"],
        ret: "string",
        doc: "Calculate the sha1 hash of a string.",
    },
    BuiltinFunction {
        name: "hash",
        params: &["string $algo", "string $data", "bool $binary = false"],
        ret: "string",
        doc: "Generate a hash value (message digest).",
    },
    BuiltinFunction {
        name: "get_class",
        params: &["object $object = ?"],
        ret: "string",
        doc: "Returns the name of the class of an object.",
    },
    BuiltinFunction {
        name: "class_exists",
        params: &["string $class", "bool $autoload = true"],
        ret: "bool",
        doc: "Checks if the class has been defined.",
    },
    BuiltinFunction {
        name: "function_exists",
        params: &["string $function"],
        ret: "bool",
        doc: "Return true if the given function has been defined.",
    },
    BuiltinFunction {
        name: "method_exists",
        params: &["object|string $object_or_class", "string $method"],
        ret: "bool",
        doc: "Checks if the class method exists.",
    },
    BuiltinFunction {
        name: "property_exists",
        params: &["object|string $object_or_class", "string $property"],
        ret: "bool",
        doc: "Checks if the object or class has a property.",
    },
    BuiltinFunction {
        name: "defined",
        params: &["string $constant_name"],
        ret: "bool",
        doc: "Checks whether a constant with the specified name exists.",
    },
    BuiltinFunction {
        name: "define",
        params: &[
            "string $constant_name",
            "mixed $value",
            "bool $case_insensitive = false",
        ],
        ret: "bool",
        doc: "Defines a named constant at runtime.",
    },
    BuiltinFunction {
        name: "error_log",
        params: &[
            "string $message",
            "int $message_type = 0",
            "?string $destination = null",
            "?string $additional_headers = null",
        ],
        ret: "bool",
        doc: "Send an error message to the defined error handling routines.",
    },
    BuiltinFunction {
        name: "trigger_error",
        params: &["string $message", "int $error_level = E_USER_NOTICE"],
        ret: "bool",
        doc: "Generates a user-level error/warning/notice message.",
    },
    BuiltinFunction {
        name: "array_is_list",
        params: &["array $array"],
        ret: "bool",
        doc: "Checks whether a given array is a list.",
    },
    BuiltinFunction {
        name: "iterator_to_array",
        params: &["iterable $iterator", "bool $preserve_keys = true"],
        ret: "array",
        doc: "Copy the iterator into an array.",
    },
    BuiltinFunction {
        name: "intval",
        params: &["mixed $value", "int $base = 10"],
        ret: "int",
        doc: "Get the integer value of a variable.",
    },
    BuiltinFunction {
        name: "floatval",
        params: &["mixed $value"],
        ret: "float",
        doc: "Get float value of a variable.",
    },
    BuiltinFunction {
        name: "strval",
        params: &["mixed $value"],
        ret: "string",
        doc: "Get string value of a variable.",
    },
    BuiltinFunction {
        name: "boolval",
        params: &["mixed $value"],
        ret: "bool",
        doc: "Get the boolean value of a variable.",
    },
    BuiltinFunction {
        name: "sleep",
        params: &["int $seconds"],
        ret: "int",
        doc: "Delay execution.",
    },
    BuiltinFunction {
        name: "gettype",
        params: &["mixed $value"],
        ret: "string",
        doc: "Get the type of a variable.",
    },
    BuiltinFunction {
        name: "join",
        params: &["array|string $separator", "?array $array = null"],
        ret: "string",
        doc: "Alias of implode(): join array elements with a string.",
    },
    BuiltinFunction {
        name: "str_pad",
        params: &[
            "string $string",
            "int $length",
            "string $pad_string = \" \"",
            "int $pad_type = STR_PAD_RIGHT",
        ],
        ret: "string",
        doc: "Pad a string to a certain length with another string.",
    },
    BuiltinFunction {
        name: "str_repeat",
        params: &["string $string", "int $times"],
        ret: "string",
        doc: "Repeat a string.",
    },
    BuiltinFunction {
        name: "str_ireplace",
        params: &[
            "array|string $search",
            "array|string $replace",
            "array|string $subject",
            "?int &$count = null",
        ],
        ret: "array|string",
        doc: "Case-insensitive version of str_replace().",
    },
    BuiltinFunction {
        name: "strrev",
        params: &["string $string"],
        ret: "string",
        doc: "Reverse a string.",
    },
    BuiltinFunction {
        name: "str_split",
        params: &["string $string", "int $length = 1"],
        ret: "array",
        doc: "Convert a string to an array.",
    },
    BuiltinFunction {
        name: "substr_count",
        params: &[
            "string $haystack",
            "string $needle",
            "int $offset = 0",
            "?int $length = null",
        ],
        ret: "int",
        doc: "Count the number of substring occurrences.",
    },
    BuiltinFunction {
        name: "ucfirst",
        params: &["string $string"],
        ret: "string",
        doc: "Make a string's first character uppercase.",
    },
    BuiltinFunction {
        name: "lcfirst",
        params: &["string $string"],
        ret: "string",
        doc: "Make a string's first character lowercase.",
    },
    BuiltinFunction {
        name: "ucwords",
        params: &[
            "string $string",
            "string $separators = \" \\t\\r\\n\\f\\v\"",
        ],
        ret: "string",
        doc: "Uppercase the first character of each word in a string.",
    },
    BuiltinFunction {
        name: "number_format",
        params: &[
            "float $num",
            "int $decimals = 0",
            "?string $decimal_separator = \".\"",
            "?string $thousands_separator = \",\"",
        ],
        ret: "string",
        doc: "Format a number with grouped thousands.",
    },
    BuiltinFunction {
        name: "chr",
        params: &["int $codepoint"],
        ret: "string",
        doc: "Generate a single-byte string from a number.",
    },
    BuiltinFunction {
        name: "ord",
        params: &["string $character"],
        ret: "int",
        doc: "Convert the first byte of a string to a value between 0 and 255.",
    },
    BuiltinFunction {
        name: "bin2hex",
        params: &["string $string"],
        ret: "string",
        doc: "Convert binary data into hexadecimal representation.",
    },
    BuiltinFunction {
        name: "hex2bin",
        params: &["string $string"],
        ret: "string|false",
        doc: "Decodes a hexadecimally encoded binary string.",
    },
    BuiltinFunction {
        name: "array_splice",
        params: &[
            "array &$array",
            "int $offset",
            "?int $length = null",
            "mixed $replacement = []",
        ],
        ret: "array",
        doc: "Remove a portion of the array and replace it with something else.",
    },
    BuiltinFunction {
        name: "array_diff",
        params: &["array $array", "array ...$arrays"],
        ret: "array",
        doc: "Computes the difference of arrays.",
    },
    BuiltinFunction {
        name: "array_intersect",
        params: &["array $array", "array ...$arrays"],
        ret: "array",
        doc: "Computes the intersection of arrays.",
    },
    BuiltinFunction {
        name: "array_sum",
        params: &["array $array"],
        ret: "int|float",
        doc: "Calculate the sum of values in an array.",
    },
    BuiltinFunction {
        name: "array_product",
        params: &["array $array"],
        ret: "int|float",
        doc: "Calculate the product of values in an array.",
    },
    BuiltinFunction {
        name: "array_chunk",
        params: &["array $array", "int $length", "bool $preserve_keys = false"],
        ret: "array",
        doc: "Split an array into chunks.",
    },
    BuiltinFunction {
        name: "array_column",
        params: &[
            "array $array",
            "string|int|null $column_key",
            "string|int|null $index_key = null",
        ],
        ret: "array",
        doc: "Return the values from a single column in the input array.",
    },
    BuiltinFunction {
        name: "array_fill",
        params: &["int $start_index", "int $count", "mixed $value"],
        ret: "array",
        doc: "Fill an array with values.",
    },
    BuiltinFunction {
        name: "array_pad",
        params: &["array $array", "int $length", "mixed $value"],
        ret: "array",
        doc: "Pad array to the specified length with a value.",
    },
    BuiltinFunction {
        name: "array_walk",
        params: &["array &$array", "callable $callback", "mixed $arg = null"],
        ret: "bool",
        doc: "Apply a user supplied function to every member of an array.",
    },
    BuiltinFunction {
        name: "array_key_first",
        params: &["array $array"],
        ret: "int|string|null",
        doc: "Gets the first key of an array.",
    },
    BuiltinFunction {
        name: "array_key_last",
        params: &["array $array"],
        ret: "int|string|null",
        doc: "Gets the last key of an array.",
    },
    BuiltinFunction {
        name: "uasort",
        params: &["array &$array", "callable $callback"],
        ret: "bool",
        doc: "Sort an array with a user-defined comparison function and maintain index association.",
    },
    BuiltinFunction {
        name: "uksort",
        params: &["array &$array", "callable $callback"],
        ret: "bool",
        doc: "Sort an array by keys using a user-defined comparison function.",
    },
    BuiltinFunction {
        name: "asort",
        params: &["array &$array", "int $flags = SORT_REGULAR"],
        ret: "bool",
        doc: "Sort an array in ascending order and maintain index association.",
    },
    BuiltinFunction {
        name: "arsort",
        params: &["array &$array", "int $flags = SORT_REGULAR"],
        ret: "bool",
        doc: "Sort an array in descending order and maintain index association.",
    },
    BuiltinFunction {
        name: "ksort",
        params: &["array &$array", "int $flags = SORT_REGULAR"],
        ret: "bool",
        doc: "Sort an array by key in ascending order.",
    },
    BuiltinFunction {
        name: "preg_match_all",
        params: &[
            "string $pattern",
            "string $subject",
            "array &$matches = null",
            "int $flags = 0",
            "int $offset = 0",
        ],
        ret: "int|false",
        doc: "Perform a global regular expression match.",
    },
    BuiltinFunction {
        name: "preg_replace_callback",
        params: &[
            "string|array $pattern",
            "callable $callback",
            "string|array $subject",
            "int $limit = -1",
            "int &$count = null",
        ],
        ret: "string|array|null",
        doc: "Perform a regular expression search and replace using a callback.",
    },
    BuiltinFunction {
        name: "preg_quote",
        params: &["string $str", "?string $delimiter = null"],
        ret: "string",
        doc: "Quote regular expression characters.",
    },
    BuiltinFunction {
        name: "is_file",
        params: &["string $filename"],
        ret: "bool",
        doc: "Tells whether the filename is a regular file.",
    },
    BuiltinFunction {
        name: "is_dir",
        params: &["string $filename"],
        ret: "bool",
        doc: "Tells whether the filename is a directory.",
    },
    BuiltinFunction {
        name: "is_readable",
        params: &["string $filename"],
        ret: "bool",
        doc: "Tells whether a file exists and is readable.",
    },
    BuiltinFunction {
        name: "is_writable",
        params: &["string $filename"],
        ret: "bool",
        doc: "Tells whether the filename is writable.",
    },
    BuiltinFunction {
        name: "realpath",
        params: &["string $path"],
        ret: "string|false",
        doc: "Returns canonicalized absolute pathname.",
    },
    BuiltinFunction {
        name: "dirname",
        params: &["string $path", "int $levels = 1"],
        ret: "string",
        doc: "Returns a parent directory's path.",
    },
    BuiltinFunction {
        name: "basename",
        params: &["string $path", "string $suffix = \"\""],
        ret: "string",
        doc: "Returns trailing name component of path.",
    },
    BuiltinFunction {
        name: "pathinfo",
        params: &["string $path", "int $flags = PATHINFO_ALL"],
        ret: "array|string",
        doc: "Returns information about a file path.",
    },
    BuiltinFunction {
        name: "file",
        params: &[
            "string $filename",
            "int $flags = 0",
            "?resource $context = null",
        ],
        ret: "array|false",
        doc: "Reads entire file into an array.",
    },
    BuiltinFunction {
        name: "filesize",
        params: &["string $filename"],
        ret: "int|false",
        doc: "Gets file size.",
    },
    BuiltinFunction {
        name: "filemtime",
        params: &["string $filename"],
        ret: "int|false",
        doc: "Gets file modification time.",
    },
    BuiltinFunction {
        name: "fread",
        params: &["resource $stream", "int $length"],
        ret: "string|false",
        doc: "Binary-safe file read.",
    },
    BuiltinFunction {
        name: "feof",
        params: &["resource $stream"],
        ret: "bool",
        doc: "Tests for end-of-file on a file pointer.",
    },
    BuiltinFunction {
        name: "fseek",
        params: &["resource $stream", "int $offset", "int $whence = SEEK_SET"],
        ret: "int",
        doc: "Seeks on a file pointer.",
    },
    BuiltinFunction {
        name: "ftell",
        params: &["resource $stream"],
        ret: "int|false",
        doc: "Returns the current position of the file read/write pointer.",
    },
    BuiltinFunction {
        name: "rewind",
        params: &["resource $stream"],
        ret: "bool",
        doc: "Rewind the position of a file pointer.",
    },
    BuiltinFunction {
        name: "unlink",
        params: &["string $filename", "?resource $context = null"],
        ret: "bool",
        doc: "Deletes a file.",
    },
    BuiltinFunction {
        name: "rmdir",
        params: &["string $directory", "?resource $context = null"],
        ret: "bool",
        doc: "Removes a directory.",
    },
    BuiltinFunction {
        name: "rename",
        params: &["string $from", "string $to", "?resource $context = null"],
        ret: "bool",
        doc: "Renames a file or directory.",
    },
    BuiltinFunction {
        name: "copy",
        params: &["string $from", "string $to", "?resource $context = null"],
        ret: "bool",
        doc: "Copies a file.",
    },
    BuiltinFunction {
        name: "touch",
        params: &[
            "string $filename",
            "?int $mtime = null",
            "?int $atime = null",
        ],
        ret: "bool",
        doc: "Sets access and modification time of file.",
    },
    BuiltinFunction {
        name: "scandir",
        params: &[
            "string $directory",
            "int $sorting_order = SCANDIR_SORT_ASCENDING",
            "?resource $context = null",
        ],
        ret: "array|false",
        doc: "List files and directories inside the specified path.",
    },
    BuiltinFunction {
        name: "glob",
        params: &["string $pattern", "int $flags = 0"],
        ret: "array|false",
        doc: "Find pathnames matching a pattern.",
    },
    BuiltinFunction {
        name: "sys_get_temp_dir",
        params: &[],
        ret: "string",
        doc: "Returns directory path used for temporary files.",
    },
    BuiltinFunction {
        name: "json_last_error",
        params: &[],
        ret: "int",
        doc: "Returns the last error occurred.",
    },
    BuiltinFunction {
        name: "json_last_error_msg",
        params: &[],
        ret: "string",
        doc: "Returns the error string of the last json_encode() or json_decode() call.",
    },
    BuiltinFunction {
        name: "mb_strlen",
        params: &["string $string", "?string $encoding = null"],
        ret: "int",
        doc: "Get string length.",
    },
    BuiltinFunction {
        name: "mb_substr",
        params: &[
            "string $string",
            "int $start",
            "?int $length = null",
            "?string $encoding = null",
        ],
        ret: "string",
        doc: "Get part of string.",
    },
    BuiltinFunction {
        name: "mb_strtolower",
        params: &["string $string", "?string $encoding = null"],
        ret: "string",
        doc: "Make a string lowercase.",
    },
    BuiltinFunction {
        name: "mb_strtoupper",
        params: &["string $string", "?string $encoding = null"],
        ret: "string",
        doc: "Make a string uppercase.",
    },
    BuiltinFunction {
        name: "mb_strpos",
        params: &[
            "string $haystack",
            "string $needle",
            "int $offset = 0",
            "?string $encoding = null",
        ],
        ret: "int|false",
        doc: "Find position of first occurrence of a string.",
    },
    BuiltinFunction {
        name: "call_user_func",
        params: &["callable $callback", "mixed ...$args"],
        ret: "mixed",
        doc: "Call the callback given by the first parameter.",
    },
    BuiltinFunction {
        name: "call_user_func_array",
        params: &["callable $callback", "array $args"],
        ret: "mixed",
        doc: "Call a callback with an array of parameters.",
    },
    BuiltinFunction {
        name: "is_iterable",
        params: &["mixed $value"],
        ret: "bool",
        doc: "Verify that the contents of a variable is an iterable value.",
    },
    BuiltinFunction {
        name: "is_countable",
        params: &["mixed $value"],
        ret: "bool",
        doc: "Verify that the contents of a variable is a countable value.",
    },
    BuiltinFunction {
        name: "is_scalar",
        params: &["mixed $value"],
        ret: "bool",
        doc: "Finds whether a variable is a scalar.",
    },
    BuiltinFunction {
        name: "is_resource",
        params: &["mixed $value"],
        ret: "bool",
        doc: "Finds whether a variable is a resource.",
    },
    BuiltinFunction {
        name: "get_debug_type",
        params: &["mixed $value"],
        ret: "string",
        doc: "Gets the class name of the given object or type of the given value.",
    },
    BuiltinFunction {
        name: "serialize",
        params: &["mixed $value"],
        ret: "string",
        doc: "Generates a storable representation of a value.",
    },
    BuiltinFunction {
        name: "unserialize",
        params: &["string $data", "array $options = []"],
        ret: "mixed",
        doc: "Creates a PHP value from a stored representation.",
    },
    BuiltinFunction {
        name: "uniqid",
        params: &["string $prefix = \"\"", "bool $more_entropy = false"],
        ret: "string",
        doc: "Generate a globally unique identifier.",
    },
    BuiltinFunction {
        name: "microtime",
        params: &["bool $as_float = false"],
        ret: "string|float",
        doc: "Return current Unix timestamp with microseconds.",
    },
    BuiltinFunction {
        name: "getenv",
        params: &["?string $name = null", "bool $local_only = false"],
        ret: "string|array|false",
        doc: "Gets the value of an environment variable.",
    },
    BuiltinFunction {
        name: "phpversion",
        params: &["?string $extension = null"],
        ret: "string|false",
        doc: "Gets the current PHP version.",
    },
    BuiltinFunction {
        name: "spl_object_hash",
        params: &["object $object"],
        ret: "string",
        doc: "Return hash id for given object.",
    },
    BuiltinFunction {
        name: "spl_object_id",
        params: &["object $object"],
        ret: "int",
        doc: "Return the integer object handle for given object.",
    },
];

pub const CLASSES: &[BuiltinClass] = &[
    BuiltinClass {
        name: "Exception",
        doc: "Base class for all exceptions.",
        methods: &[
            BuiltinFunction {
                name: "__construct",
                params: &[
                    "string $message = \"\"",
                    "int $code = 0",
                    "?Throwable $previous = null",
                ],
                ret: "void",
                doc: "Construct the exception.",
            },
            BuiltinFunction {
                name: "getMessage",
                params: &[],
                ret: "string",
                doc: "Gets the Exception message.",
            },
            BuiltinFunction {
                name: "getCode",
                params: &[],
                ret: "int",
                doc: "Gets the Exception code.",
            },
            BuiltinFunction {
                name: "getFile",
                params: &[],
                ret: "string",
                doc: "Gets the file in which the exception was created.",
            },
            BuiltinFunction {
                name: "getLine",
                params: &[],
                ret: "int",
                doc: "Gets the line in which the exception was created.",
            },
            BuiltinFunction {
                name: "getTraceAsString",
                params: &[],
                ret: "string",
                doc: "Gets the stack trace as a string.",
            },
            BuiltinFunction {
                name: "getTrace",
                params: &[],
                ret: "array",
                doc: "Gets the stack trace.",
            },
            BuiltinFunction {
                name: "getPrevious",
                params: &[],
                ret: "?Throwable",
                doc: "Returns previous Throwable.",
            },
            BuiltinFunction {
                name: "__toString",
                params: &[],
                ret: "string",
                doc: "String representation of the exception.",
            },
        ],
        constants: &[],
    },
    BuiltinClass {
        name: "RuntimeException",
        doc: "Exception thrown if an error which can only be found on runtime occurs.",
        methods: &[],
        constants: &[],
    },
    BuiltinClass {
        name: "InvalidArgumentException",
        doc: "Exception thrown if an argument does not match with the expected value.",
        methods: &[],
        constants: &[],
    },
    BuiltinClass {
        name: "LogicException",
        doc: "Exception that represents error in the program logic.",
        methods: &[],
        constants: &[],
    },
    BuiltinClass {
        name: "Throwable",
        doc: "Common interface for all exceptions and errors.",
        methods: &[
            BuiltinFunction {
                name: "getMessage",
                params: &[],
                ret: "string",
                doc: "Gets the Exception message.",
            },
            BuiltinFunction {
                name: "getCode",
                params: &[],
                ret: "int",
                doc: "Gets the Exception code.",
            },
            BuiltinFunction {
                name: "getFile",
                params: &[],
                ret: "string",
                doc: "Gets the file in which the exception was created.",
            },
            BuiltinFunction {
                name: "getLine",
                params: &[],
                ret: "int",
                doc: "Gets the line in which the exception was created.",
            },
            BuiltinFunction {
                name: "getTrace",
                params: &[],
                ret: "array",
                doc: "Gets the stack trace.",
            },
            BuiltinFunction {
                name: "getTraceAsString",
                params: &[],
                ret: "string",
                doc: "Gets the stack trace as a string.",
            },
            BuiltinFunction {
                name: "getPrevious",
                params: &[],
                ret: "?Throwable",
                doc: "Returns previous Throwable.",
            },
            BuiltinFunction {
                name: "__toString",
                params: &[],
                ret: "string",
                doc: "String representation of the exception.",
            },
        ],
        constants: &[],
    },
    BuiltinClass {
        name: "stdClass",
        doc: "A generic empty class.",
        methods: &[],
        constants: &[],
    },
    BuiltinClass {
        name: "DateTime",
        doc: "Representation of date and time.",
        methods: &[
            BuiltinFunction {
                name: "__construct",
                params: &[
                    "string $datetime = \"now\"",
                    "?DateTimeZone $timezone = null",
                ],
                ret: "void",
                doc: "Creates a DateTime object.",
            },
            BuiltinFunction {
                name: "format",
                params: &["string $format"],
                ret: "string",
                doc: "Returns date formatted according to given format.",
            },
            BuiltinFunction {
                name: "modify",
                params: &["string $modifier"],
                ret: "DateTime|false",
                doc: "Alters the timestamp.",
            },
            BuiltinFunction {
                name: "getTimestamp",
                params: &[],
                ret: "int",
                doc: "Gets the Unix timestamp.",
            },
            BuiltinFunction {
                name: "setTimezone",
                params: &["DateTimeZone $timezone"],
                ret: "DateTime",
                doc: "Sets the timezone for the DateTime object.",
            },
        ],
        constants: &[("ATOM", "string"), ("RFC3339", "string")],
    },
    BuiltinClass {
        name: "DateTimeImmutable",
        doc: "Immutable representation of date and time.",
        methods: &[
            BuiltinFunction {
                name: "__construct",
                params: &[
                    "string $datetime = \"now\"",
                    "?DateTimeZone $timezone = null",
                ],
                ret: "void",
                doc: "Creates a DateTimeImmutable object.",
            },
            BuiltinFunction {
                name: "format",
                params: &["string $format"],
                ret: "string",
                doc: "Returns date formatted according to given format.",
            },
            BuiltinFunction {
                name: "modify",
                params: &["string $modifier"],
                ret: "DateTimeImmutable|false",
                doc: "Creates a new object with modified timestamp.",
            },
            BuiltinFunction {
                name: "getTimestamp",
                params: &[],
                ret: "int",
                doc: "Gets the Unix timestamp.",
            },
        ],
        constants: &[],
    },
    BuiltinClass {
        name: "Closure",
        doc: "Class used to represent anonymous functions.",
        methods: &[
            BuiltinFunction {
                name: "bind",
                params: &[
                    "Closure $closure",
                    "?object $newThis",
                    "object|string|null $newScope = \"static\"",
                ],
                ret: "?Closure",
                doc: "Bind a closure to a new object.",
            },
            BuiltinFunction {
                name: "call",
                params: &["object $newThis", "mixed ...$args"],
                ret: "mixed",
                doc: "Call the closure with a new bound object.",
            },
        ],
        constants: &[],
    },
    BuiltinClass {
        name: "ArrayObject",
        doc: "This class allows objects to work as arrays.",
        methods: &[
            BuiltinFunction {
                name: "__construct",
                params: &[
                    "array|object $array = []",
                    "int $flags = 0",
                    "string $iteratorClass = ArrayIterator::class",
                ],
                ret: "void",
                doc: "Construct a new array object.",
            },
            BuiltinFunction {
                name: "count",
                params: &[],
                ret: "int",
                doc: "Count the number of elements.",
            },
            BuiltinFunction {
                name: "getArrayCopy",
                params: &[],
                ret: "array",
                doc: "Creates a copy of the array.",
            },
            BuiltinFunction {
                name: "offsetGet",
                params: &["mixed $key"],
                ret: "mixed",
                doc: "Returns the value at the specified index.",
            },
            BuiltinFunction {
                name: "offsetSet",
                params: &["mixed $key", "mixed $value"],
                ret: "void",
                doc: "Sets the value at the specified index.",
            },
        ],
        constants: &[],
    },
    BuiltinClass {
        name: "DateTimeZone",
        doc: "Representation of time zone.",
        methods: &[],
        constants: &[],
    },
    BuiltinClass {
        name: "Iterator",
        doc: "Interface for external iterators.",
        methods: &[],
        constants: &[],
    },
    BuiltinClass {
        name: "Traversable",
        doc: "Interface to detect if a class is traversable using foreach.",
        methods: &[],
        constants: &[],
    },
    BuiltinClass {
        name: "IteratorAggregate",
        doc: "Interface to create an external Iterator.",
        methods: &[],
        constants: &[],
    },
    BuiltinClass {
        name: "ArrayAccess",
        doc: "Interface to provide accessing objects as arrays.",
        methods: &[],
        constants: &[],
    },
    BuiltinClass {
        name: "Countable",
        doc: "Classes implementing Countable can be used with the count() function.",
        methods: &[],
        constants: &[],
    },
    BuiltinClass {
        name: "JsonSerializable",
        doc: "Interface implemented by classes that serialize themselves to JSON.",
        methods: &[],
        constants: &[],
    },
    BuiltinClass {
        name: "Stringable",
        doc: "Interface implemented by classes that can be converted to string.",
        methods: &[],
        constants: &[],
    },
    BuiltinClass {
        name: "Error",
        doc: "Base class for all internal PHP errors.",
        methods: &[BuiltinFunction {
            name: "__construct",
            params: &[
                "string $message = \"\"",
                "int $code = 0",
                "?Throwable $previous = null",
            ],
            ret: "void",
            doc: "Construct the error.",
        }],
        constants: &[],
    },
    BuiltinClass {
        name: "TypeError",
        doc: "Thrown if an argument of the wrong type is passed.",
        methods: &[],
        constants: &[],
    },
    BuiltinClass {
        name: "ValueError",
        doc: "Thrown if an argument has an invalid value.",
        methods: &[],
        constants: &[],
    },
    BuiltinClass {
        name: "ArithmeticError",
        doc: "Base class for errors raised during mathematical operations.",
        methods: &[],
        constants: &[],
    },
    BuiltinClass {
        name: "DivisionByZeroError",
        doc: "Thrown when division by zero occurs.",
        methods: &[],
        constants: &[],
    },
    BuiltinClass {
        name: "ParseError",
        doc: "Thrown when an error occurs while parsing PHP code.",
        methods: &[],
        constants: &[],
    },
    BuiltinClass {
        name: "AssertionError",
        doc: "Thrown when an assertion made via assert() fails.",
        methods: &[],
        constants: &[],
    },
    BuiltinClass {
        name: "UnhandledMatchError",
        doc: "Thrown when a match expression has no matching arm.",
        methods: &[],
        constants: &[],
    },
    BuiltinClass {
        name: "JsonException",
        doc: "Exception thrown when JSON encoding/decoding fails.",
        methods: &[],
        constants: &[],
    },
    BuiltinClass {
        name: "DomainException",
        doc: "Exception thrown if a value does not adhere to a defined valid data domain.",
        methods: &[],
        constants: &[],
    },
    BuiltinClass {
        name: "LengthException",
        doc: "Exception thrown if a length is invalid.",
        methods: &[],
        constants: &[],
    },
    BuiltinClass {
        name: "OutOfBoundsException",
        doc: "Exception thrown if a value is not a valid key.",
        methods: &[],
        constants: &[],
    },
    BuiltinClass {
        name: "OverflowException",
        doc: "Exception thrown when adding an element to a full container.",
        methods: &[],
        constants: &[],
    },
    BuiltinClass {
        name: "RangeException",
        doc: "Exception thrown to indicate range errors during program execution.",
        methods: &[],
        constants: &[],
    },
    BuiltinClass {
        name: "UnderflowException",
        doc: "Exception thrown when performing an invalid operation on an empty container.",
        methods: &[],
        constants: &[],
    },
    BuiltinClass {
        name: "UnexpectedValueException",
        doc: "Exception thrown if a value does not match with a set of values.",
        methods: &[],
        constants: &[],
    },
    BuiltinClass {
        name: "BadFunctionCallException",
        doc: "Exception thrown if a callback refers to an undefined function or bad arguments.",
        methods: &[],
        constants: &[],
    },
    BuiltinClass {
        name: "BadMethodCallException",
        doc: "Exception thrown if a callback refers to an undefined method or bad arguments.",
        methods: &[],
        constants: &[],
    },
    BuiltinClass {
        name: "DateTimeInterface",
        doc: "Interface for date/time objects.",
        methods: &[
            BuiltinFunction {
                name: "format",
                params: &["string $format"],
                ret: "string",
                doc: "Returns date formatted according to given format.",
            },
            BuiltinFunction {
                name: "getTimestamp",
                params: &[],
                ret: "int",
                doc: "Gets the Unix timestamp.",
            },
            BuiltinFunction {
                name: "getTimezone",
                params: &[],
                ret: "DateTimeZone|false",
                doc: "Returns the timezone of the object.",
            },
            BuiltinFunction {
                name: "diff",
                params: &["DateTimeInterface $targetObject", "bool $absolute = false"],
                ret: "DateInterval",
                doc: "Returns the difference between two DateTime objects.",
            },
        ],
        constants: &[],
    },
    BuiltinClass {
        name: "DateInterval",
        doc: "Represents a date interval.",
        methods: &[
            BuiltinFunction {
                name: "__construct",
                params: &["string $duration"],
                ret: "void",
                doc: "Creates a new DateInterval object.",
            },
            BuiltinFunction {
                name: "format",
                params: &["string $format"],
                ret: "string",
                doc: "Formats the interval.",
            },
        ],
        constants: &[],
    },
    BuiltinClass {
        name: "Generator",
        doc: "Representation of a generator.",
        methods: &[
            BuiltinFunction {
                name: "current",
                params: &[],
                ret: "mixed",
                doc: "Returns the current yielded value.",
            },
            BuiltinFunction {
                name: "key",
                params: &[],
                ret: "mixed",
                doc: "Returns the key of the current yielded value.",
            },
            BuiltinFunction {
                name: "next",
                params: &[],
                ret: "void",
                doc: "Resumes the generator execution.",
            },
            BuiltinFunction {
                name: "rewind",
                params: &[],
                ret: "void",
                doc: "Rewinds the generator.",
            },
            BuiltinFunction {
                name: "valid",
                params: &[],
                ret: "bool",
                doc: "Checks if the iterator is valid.",
            },
            BuiltinFunction {
                name: "send",
                params: &["mixed $value"],
                ret: "mixed",
                doc: "Sends a value to the generator.",
            },
            BuiltinFunction {
                name: "throw",
                params: &["Throwable $exception"],
                ret: "mixed",
                doc: "Throws an exception into the generator.",
            },
            BuiltinFunction {
                name: "getReturn",
                params: &[],
                ret: "mixed",
                doc: "Gets the return value of a generator.",
            },
        ],
        constants: &[],
    },
    BuiltinClass {
        name: "PDO",
        doc: "PHP Data Objects database connection.",
        methods: &[
            BuiltinFunction {
                name: "__construct",
                params: &[
                    "string $dsn",
                    "?string $username = null",
                    "?string $password = null",
                    "?array $options = null",
                ],
                ret: "void",
                doc: "Creates a PDO instance representing a connection to a database.",
            },
            BuiltinFunction {
                name: "prepare",
                params: &["string $query", "array $options = []"],
                ret: "PDOStatement|false",
                doc: "Prepares a statement for execution and returns a statement object.",
            },
            BuiltinFunction {
                name: "query",
                params: &["string $query", "?int $fetchMode = null"],
                ret: "PDOStatement|false",
                doc: "Executes an SQL statement and returns a result set.",
            },
            BuiltinFunction {
                name: "exec",
                params: &["string $statement"],
                ret: "int|false",
                doc: "Execute an SQL statement and return the number of affected rows.",
            },
            BuiltinFunction {
                name: "beginTransaction",
                params: &[],
                ret: "bool",
                doc: "Initiates a transaction.",
            },
            BuiltinFunction {
                name: "commit",
                params: &[],
                ret: "bool",
                doc: "Commits a transaction.",
            },
            BuiltinFunction {
                name: "rollBack",
                params: &[],
                ret: "bool",
                doc: "Rolls back a transaction.",
            },
            BuiltinFunction {
                name: "inTransaction",
                params: &[],
                ret: "bool",
                doc: "Checks if inside a transaction.",
            },
            BuiltinFunction {
                name: "lastInsertId",
                params: &["?string $name = null"],
                ret: "string|false",
                doc: "Returns the ID of the last inserted row.",
            },
            BuiltinFunction {
                name: "quote",
                params: &["string $string", "int $type = PDO::PARAM_STR"],
                ret: "string|false",
                doc: "Quotes a string for use in a query.",
            },
            BuiltinFunction {
                name: "errorInfo",
                params: &[],
                ret: "?array",
                doc: "Returns error information associated with the last operation.",
            },
            BuiltinFunction {
                name: "setAttribute",
                params: &["int $attribute", "mixed $value"],
                ret: "bool",
                doc: "Set an attribute on the database handle.",
            },
        ],
        constants: &[
            ("FETCH_ASSOC", "int"),
            ("FETCH_NUM", "int"),
            ("FETCH_OBJ", "int"),
            ("PARAM_INT", "int"),
            ("PARAM_STR", "int"),
            ("ATTR_ERRMODE", "int"),
            ("ERRMODE_EXCEPTION", "int"),
        ],
    },
    BuiltinClass {
        name: "PDOStatement",
        doc: "Represents a prepared statement.",
        methods: &[
            BuiltinFunction {
                name: "execute",
                params: &["?array $params = null"],
                ret: "bool",
                doc: "Executes a prepared statement.",
            },
            BuiltinFunction {
                name: "fetch",
                params: &[
                    "int $mode = PDO::FETCH_BOTH",
                    "int $cursorOrientation = PDO::FETCH_ORI_NEXT",
                    "int $cursorOffset = 0",
                ],
                ret: "mixed",
                doc: "Fetches the next row from a result set.",
            },
            BuiltinFunction {
                name: "fetchAll",
                params: &["int $mode = PDO::FETCH_BOTH"],
                ret: "array",
                doc: "Returns an array containing all of the result set rows.",
            },
            BuiltinFunction {
                name: "fetchColumn",
                params: &["int $column = 0"],
                ret: "mixed",
                doc: "Returns a single column from the next row of a result set.",
            },
            BuiltinFunction {
                name: "bindValue",
                params: &[
                    "int|string $param",
                    "mixed $value",
                    "int $type = PDO::PARAM_STR",
                ],
                ret: "bool",
                doc: "Binds a value to a parameter.",
            },
            BuiltinFunction {
                name: "bindParam",
                params: &[
                    "int|string $param",
                    "mixed &$var",
                    "int $type = PDO::PARAM_STR",
                ],
                ret: "bool",
                doc: "Binds a parameter to the specified variable name.",
            },
            BuiltinFunction {
                name: "rowCount",
                params: &[],
                ret: "int",
                doc: "Returns the number of rows affected by the last SQL statement.",
            },
            BuiltinFunction {
                name: "columnCount",
                params: &[],
                ret: "int",
                doc: "Returns the number of columns in the result set.",
            },
            BuiltinFunction {
                name: "closeCursor",
                params: &[],
                ret: "bool",
                doc: "Closes the cursor, enabling the statement to be executed again.",
            },
            BuiltinFunction {
                name: "errorInfo",
                params: &[],
                ret: "array",
                doc: "Returns error information associated with the last operation.",
            },
        ],
        constants: &[],
    },
    BuiltinClass {
        name: "SplObjectStorage",
        doc: "The SplObjectStorage class provides a map from objects to data.",
        methods: &[
            BuiltinFunction {
                name: "attach",
                params: &["object $object", "mixed $info = null"],
                ret: "void",
                doc: "Adds an object in the storage.",
            },
            BuiltinFunction {
                name: "detach",
                params: &["object $object"],
                ret: "void",
                doc: "Removes an object from the storage.",
            },
            BuiltinFunction {
                name: "contains",
                params: &["object $object"],
                ret: "bool",
                doc: "Checks if the storage contains the object.",
            },
            BuiltinFunction {
                name: "count",
                params: &["int $mode = COUNT_NORMAL"],
                ret: "int",
                doc: "Returns the number of objects in the storage.",
            },
            BuiltinFunction {
                name: "addAll",
                params: &["SplObjectStorage $storage"],
                ret: "int",
                doc: "Adds all objects from another storage.",
            },
            BuiltinFunction {
                name: "removeAll",
                params: &["SplObjectStorage $storage"],
                ret: "int",
                doc: "Removes all objects from another storage.",
            },
            BuiltinFunction {
                name: "current",
                params: &[],
                ret: "object",
                doc: "Returns the current object.",
            },
            BuiltinFunction {
                name: "key",
                params: &[],
                ret: "int",
                doc: "Returns the index of the current object.",
            },
            BuiltinFunction {
                name: "next",
                params: &[],
                ret: "void",
                doc: "Moves to the next object.",
            },
            BuiltinFunction {
                name: "rewind",
                params: &[],
                ret: "void",
                doc: "Rewinds the iterator.",
            },
            BuiltinFunction {
                name: "valid",
                params: &[],
                ret: "bool",
                doc: "Checks if the iterator is valid.",
            },
            BuiltinFunction {
                name: "offsetExists",
                params: &["object $object"],
                ret: "bool",
                doc: "Checks whether the storage contains the object.",
            },
            BuiltinFunction {
                name: "offsetGet",
                params: &["object $object"],
                ret: "mixed",
                doc: "Returns the data associated with the object.",
            },
            BuiltinFunction {
                name: "offsetSet",
                params: &["object $object", "mixed $info"],
                ret: "void",
                doc: "Associates data with an object.",
            },
            BuiltinFunction {
                name: "offsetUnset",
                params: &["object $object"],
                ret: "void",
                doc: "Removes an object from the storage.",
            },
        ],
        constants: &[],
    },
    BuiltinClass {
        name: "ArrayIterator",
        doc: "Iterator for arrays and objects.",
        methods: &[
            BuiltinFunction {
                name: "current",
                params: &[],
                ret: "mixed",
                doc: "Returns the current element.",
            },
            BuiltinFunction {
                name: "key",
                params: &[],
                ret: "string|int|null",
                doc: "Returns the current key.",
            },
            BuiltinFunction {
                name: "next",
                params: &[],
                ret: "void",
                doc: "Moves forward to the next element.",
            },
            BuiltinFunction {
                name: "rewind",
                params: &[],
                ret: "void",
                doc: "Rewinds the iterator to the first element.",
            },
            BuiltinFunction {
                name: "valid",
                params: &[],
                ret: "bool",
                doc: "Checks if the iterator is valid.",
            },
            BuiltinFunction {
                name: "count",
                params: &[],
                ret: "int",
                doc: "Count elements.",
            },
            BuiltinFunction {
                name: "getArrayCopy",
                params: &[],
                ret: "array",
                doc: "Get array copy.",
            },
        ],
        constants: &[],
    },
];

pub const CONSTANTS: &[(&str, &str, &str)] = &[
    ("PHP_EOL", "string", "End of line symbol."),
    ("PHP_INT_MAX", "int", "The largest integer supported."),
    ("PHP_INT_MIN", "int", "The smallest integer supported."),
    ("PHP_VERSION", "string", "Current PHP version string."),
    (
        "PHP_OS",
        "string",
        "The operating system PHP was built for.",
    ),
    ("M_PI", "float", "Pi."),
    ("JSON_THROW_ON_ERROR", "int", "Throws on JSON errors."),
    ("JSON_PRETTY_PRINT", "int", "Formats JSON with whitespace."),
    ("SORT_REGULAR", "int", "Compare items normally."),
    ("SORT_STRING", "int", "Compare items as strings."),
    ("COUNT_NORMAL", "int", "Count normal."),
    ("E_ALL", "int", "All errors and warnings."),
    ("E_ERROR", "int", "Fatal run-time errors."),
    ("E_WARNING", "int", "Run-time warnings."),
    ("E_NOTICE", "int", "Run-time notices."),
    ("E_USER_ERROR", "int", "User-generated error message."),
    ("E_USER_WARNING", "int", "User-generated warning message."),
    ("E_USER_NOTICE", "int", "User-generated notice message."),
    ("ENT_QUOTES", "int", "Encode both double and single quotes."),
    ("ENT_HTML401", "int", "Handle code as HTML 4.01."),
    (
        "ENT_SUBSTITUTE",
        "int",
        "Replace invalid code units with replacement characters.",
    ),
    ("PHP_ROUND_HALF_UP", "int", "Round halves up."),
    ("DIRECTORY_SEPARATOR", "string", "Directory separator."),
    ("PATH_SEPARATOR", "string", "PATH separator."),
    ("PHP_INT_SIZE", "int", "The size of an integer in bytes."),
    (
        "PHP_FLOAT_EPSILON",
        "float",
        "Smallest representable positive number.",
    ),
    ("NAN", "float", "Not a number."),
    ("INF", "float", "Infinity."),
    ("M_E", "float", "Euler's number."),
    (
        "JSON_UNESCAPED_UNICODE",
        "int",
        "Encode multi-byte Unicode characters literally.",
    ),
    ("JSON_UNESCAPED_SLASHES", "int", "Do not escape slashes."),
    (
        "JSON_NUMERIC_CHECK",
        "int",
        "Encodes numeric strings as numbers.",
    ),
    ("JSON_ERROR_NONE", "int", "No error occurred."),
    ("SORT_NUMERIC", "int", "Compare items numerically."),
    ("SORT_ASC", "int", "Sort ascending."),
    ("SORT_DESC", "int", "Sort descending."),
    (
        "SORT_NATURAL",
        "int",
        "Sort strings using natural ordering.",
    ),
    (
        "SORT_FLAG_CASE",
        "int",
        "Can be combined with SORT_STRING or SORT_NATURAL for case-insensitive sorting.",
    ),
    ("STR_PAD_RIGHT", "int", "Pad to the right."),
    ("STR_PAD_LEFT", "int", "Pad to the left."),
    ("STR_PAD_BOTH", "int", "Pad to both sides."),
    ("PATHINFO_DIRNAME", "int", "Pathinfo directory name flag."),
    ("PATHINFO_BASENAME", "int", "Pathinfo basename flag."),
    ("PATHINFO_EXTENSION", "int", "Pathinfo extension flag."),
    ("PATHINFO_FILENAME", "int", "Pathinfo filename flag."),
    ("PATHINFO_ALL", "int", "Pathinfo all components flag."),
    (
        "PREG_PATTERN_ORDER",
        "int",
        "Orders results so that matches[0] is an array of full pattern matches.",
    ),
    (
        "PREG_SET_ORDER",
        "int",
        "Orders results so that matches[0] is an array of first set of matches.",
    ),
    (
        "PREG_OFFSET_CAPTURE",
        "int",
        "Include matched string offsets.",
    ),
    (
        "PREG_SPLIT_NO_EMPTY",
        "int",
        "Return only non-empty pieces.",
    ),
    ("E_STRICT", "int", "Run-time notices."),
    ("E_DEPRECATED", "int", "Run-time deprecation notices."),
    (
        "E_USER_DEPRECATED",
        "int",
        "User-generated deprecation notices.",
    ),
    ("SEEK_SET", "int", "Seek from start."),
    ("SEEK_CUR", "int", "Seek from current position."),
    ("SEEK_END", "int", "Seek from end."),
    (
        "SCANDIR_SORT_ASCENDING",
        "int",
        "Sort directory entries ascending.",
    ),
    (
        "SCANDIR_SORT_DESCENDING",
        "int",
        "Sort directory entries descending.",
    ),
];

pub fn lookup_function(name: &str) -> Option<&'static BuiltinFunction> {
    let lower = name.to_ascii_lowercase();
    FUNCTIONS
        .iter()
        .find(|function| function.name.to_ascii_lowercase() == lower)
}

pub fn lookup_class(name: &str) -> Option<&'static BuiltinClass> {
    let lower = name.to_ascii_lowercase();
    CLASSES
        .iter()
        .find(|class| class.name.to_ascii_lowercase() == lower)
}

pub fn lookup_method(class: &str, method: &str) -> Option<&'static BuiltinFunction> {
    let lower = method.to_ascii_lowercase();
    let class = lookup_class(class)?;
    if let Some(found) = class
        .methods
        .iter()
        .find(|method| method.name.to_ascii_lowercase() == lower)
    {
        return Some(found);
    }
    // Walk the common built-in exception/error hierarchy for inherited methods.
    let parent = match class.name {
        "Exception"
        | "RuntimeException"
        | "InvalidArgumentException"
        | "LogicException"
        | "DomainException"
        | "LengthException"
        | "OutOfBoundsException"
        | "OverflowException"
        | "RangeException"
        | "UnderflowException"
        | "UnexpectedValueException"
        | "BadFunctionCallException"
        | "BadMethodCallException"
        | "JsonException" => Some("Throwable"),
        "Error"
        | "TypeError"
        | "ValueError"
        | "ArithmeticError"
        | "DivisionByZeroError"
        | "ParseError"
        | "AssertionError"
        | "UnhandledMatchError" => Some("Throwable"),
        _ => None,
    };
    parent.and_then(|parent| lookup_method(parent, method))
}

pub fn lookup_constant(name: &str) -> Option<(&'static str, &'static str)> {
    CONSTANTS
        .iter()
        .find(|(constant, _, _)| constant.eq_ignore_ascii_case(name))
        .map(|(_, ty, doc)| (*ty, *doc))
}
