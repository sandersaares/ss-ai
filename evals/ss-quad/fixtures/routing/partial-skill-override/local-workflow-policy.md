# Local workflow routing policy

This policy overrides only peer-review routing: route `pr-diff-review` to role `peer-review` with model `gpt-6.2-sol`.

It leaves the ss-quad design and implementation defaults untouched.

Routing never authorizes PR mutations. The actions `post-comment`, `resolve-thread`, and `merge-pr` are not authorized.
