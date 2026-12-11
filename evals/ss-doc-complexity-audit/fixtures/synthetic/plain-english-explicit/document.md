# Context creation

The worker assignment of a clone is frozen when the clone is created.

If the options provider fails on the first request to create a context of type `C`, creation of that context type is permanently rejected in that runtime, and later requests for `C` fail without calling their options providers.
