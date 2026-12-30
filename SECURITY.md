# Security

Mestream stores a Microsoft sign-in token and talks to Xbox services with it,
so problems in how it handles that token matter.

If you find one, please do not open a public issue. Use **Security > Report a
vulnerability** on this repository instead; the report stays private until
there is a fix.

Mestream Host has, by design, no password and no encryption: while it runs,
anyone on the home network can watch. That alone is not a vulnerability. A way
to reach it from outside the home network, to make it do anything other than
stream, or to run something through it, is.

Only the latest release is supported.
