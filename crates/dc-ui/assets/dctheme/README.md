# Double Commander toolbar icons

The `cm_*` action icons of Double Commander's default theme
(`doublecmd/pixmaps/dctheme/{16x16,32x32,scalable}/actions`, upstream commit
76705275e9661c70b7ca1afefb03f3a7e0e5faea), copied unchanged. They are part of
Double Commander, GPL-2.0-or-later, used here under GPL-3.0-or-later.

They are embedded by `crates/dc-ui/build.rs` and looked up by name
(`cm_refresh`) the way upstream looks a toolbar icon up in its own theme first
(ADR-000051). To refresh them, copy the same three directories again.
