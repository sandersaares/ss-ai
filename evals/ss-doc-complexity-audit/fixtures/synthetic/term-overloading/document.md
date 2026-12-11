# Sources

A **source** is an input stream owned by the caller. The coordinator closes a source after transfer. Later, the error source identifies the original error cause through `Error::source()`.
