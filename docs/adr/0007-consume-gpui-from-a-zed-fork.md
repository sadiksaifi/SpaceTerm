# Consume GPUI from a Zed fork

Superseded by [ADR 0071](0071-consume-gpui-from-a-gpui-fork.md). GPUI moved out of the Zed repository into its own.

SpaceTerm pins GPUI to a SpaceTerm fork of Zed so its patches stay owned and validated with the dependency. Vendoring Zed or adding it as a submodule would make updates and ownership harder to track.
