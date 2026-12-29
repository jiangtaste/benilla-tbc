# Bevy reflection in the player build

This is Bevy Reflect 0.18.1 as published on crates.io. The manifest removes
`auto_register_inventory` from the default feature set. Its linker initializers
retain reflection registrations for types the player does not load generically.
Explicit registration and reflection APIs use the same code as upstream.

The development build opts into the stock inventory through
`bevy/reflect_auto_register`.
