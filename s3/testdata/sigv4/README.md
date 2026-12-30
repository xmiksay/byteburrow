# AWS SigV4 test vectors

Copied unchanged from the AWS signing test suite of
[awslabs/aws-c-auth](https://github.com/awslabs/aws-c-auth), directory
`tests/aws-signing-test-suite/v4/`, commit
`24bae874ee6964b56f1ccc9aac6cae220f699907` (fetched 2026-12-30).
Licensed under the Apache License 2.0 — see `LICENSE` in this directory
(upstream NOTICE: "AWS C Auth — Copyright Amazon.com, Inc. or its
affiliates. All Rights Reserved. SPDX-License-Identifier: Apache-2.0.").

Only the header-signing files are kept (`context.json`, `request.txt`,
`header-canonical-request.txt`, `header-string-to-sign.txt`,
`header-signature.txt`), and only the cases whose expected output is the
same under S3's rules: S3 neither normalizes the path nor encodes it twice,
so the `*-normalized`/`*-unnormalized`, `get-space-*` and `get-utf8` cases
(whose canonical URI depends on that) are left out, as are the session-token
cases (`get-vanilla-with-session-token`, `post-sts-*`: the client signs no
session token). They are checked by `s3/src/sigv4_tests.rs`.
