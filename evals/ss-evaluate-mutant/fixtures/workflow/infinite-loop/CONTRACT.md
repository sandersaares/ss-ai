# Contract

The parser consumes one byte on every iteration for nonzero input, advances past
that byte, and returns `false` as soon as it encounters `0`. It returns `true`
after consuming a complete input that contains no zero bytes, including empty
input.
