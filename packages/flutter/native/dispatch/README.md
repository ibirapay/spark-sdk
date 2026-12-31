# Generated callback relay

Build this crate for the same targets as the original native library. It uses only the Rust standard library.

Library basename: `breez_sdk_spark_bindings_dart_dispatch`.
Native asset ID: `package:breez_sdk_spark_flutter/uniffi:breez_sdk_spark_bindings_dispatch`.

Bundle it with the original library so that Rust can call these bindings' callbacks from any thread, so that an async Rust call that outlives its Dart isolate, for example across a hot restart, finishes without crashing, and so that the Rust objects of an exited isolate are freed. Without it, synchronous callbacks run only on the isolate's own thread. See docs/callback-threads.md in uniffi-dart.
