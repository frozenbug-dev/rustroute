# Base maps

Choose `reroute-light` or `reroute-dark` in the viewer's base map picker. Both use the same local tiles. The car route uses the navigation blue from the matching icon. Bike and walk keep their mode colours. The viewer starts with `reroute-light`. Both Reroute maps work without internet access after setup. The optional `rustile`, `positron` and `liberty` bases use hosted tiles. Address search and reverse geocoding use `https://search.frozenbug.dev` by default, independently of Martin. Set `RUSTROUTE_SEARCH` to another geocoder URL or leave it explicitly empty to disable lookup.

The Reroute maps and the `rustile` base's street detail come from [reroute-styles](https://github.com/frozenbug-dev/reroute-styles), which builds the tiles with rustile and serves them with Martin. In a checkout of it, run `mise run data`, `mise run build` and `mise run serve`. Its README covers regions, coverage, palettes and use in other MapLibre maps.

The viewer looks for Martin on port 3001 of its own host. Set `RUSTROUTE_TILES` to use another address. The style metadata key `reroute:route-color` sets the colour of the car route.
