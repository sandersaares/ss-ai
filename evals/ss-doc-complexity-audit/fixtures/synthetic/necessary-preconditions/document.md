# Transfer policy

The caller must validate the endpoint, may retry only after the returned recoverable error identifies a transient failure, and should preserve the original cancellation token when handing the request to the next layer.
