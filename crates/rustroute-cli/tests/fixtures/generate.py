"""Generate a small, entirely synthetic OSM PBF with the Python standard library."""
from itertools import pairwise
from pathlib import Path


def varint(n):
    assert n >= 0
    return bytes([n]) if n < 128 else bytes([128 | (n & 127)]) + varint(n >> 7)


def field(tag, data):
    if isinstance(data, int):
        return varint(tag << 3) + varint(data)
    return varint((tag << 3) | 2) + varint(len(data)) + data


def blob(name, raw):
    body = field(1, raw)
    header = field(1, name) + field(3, len(body))
    return len(header).to_bytes(4, "big") + header + body


def zig(n):
    return n * 2 if n >= 0 else -2 * n - 1


def deltas(nums):
    return b"".join(varint(zig(b - a)) for a, b in pairwise([0] + nums))


strings = {"": 0}


def sid(s):
    return varint(strings.setdefault(s, len(strings)))


def tags(pairs):
    return field(2, b"".join(map(sid, pairs))) + field(3, b"".join(map(sid, pairs.values())))


def node(n, x, y, **attrs):
    # Units of 0.001 degrees, stored as E7.
    return field(1, field(1, zig(n)) + tags(attrs) +
                 field(8, zig(y * 10000)) + field(9, zig(x * 10000)))


def way(n, refs, **attrs):
    pairs = {"highway": "residential", "oneway": "yes", **attrs}
    return field(3, field(1, n) + tags(pairs) + field(8, deltas(refs)))


def restriction(n, chain, kind, via_node=False, **attrs):
    # Deliberately put the to member first.
    roles = sid("to") + sid("via") * (len(chain) - 2) + sid("from")
    types = bytes([1] + [int(not via_node)] * (len(chain) - 2) + [1])
    if kind is not None:
        attrs["restriction"] = kind
    return field(4, field(1, n) + tags({"type": "restriction", **attrs}) +
                 field(8, roles) + field(9, deltas([chain[-1], *chain[1:-1], chain[0]])) +
                 field(10, types))


# Two approaches to node 4. A bicycle can use the shorter route.
nodes = (node(1, 0, 0) + node(2, 1, 0) + node(3, 1, 2) + node(4, 2, 0) +
         node(5, 3, 0) + node(6, 9, 0) + node(7, 10, 0))
ways = way(10, [1, 2], surface="gravel", cycleway="lane") + way(11, [2, 4]) + way(12, [1, 3]) + way(13, [3, 4])
ways += way(14, [4, 5]) + way(15, [6, 7])
rels = restriction(101, [11, 4, 14], "no_right_turn", True, **{"except": "bicycle"})

# A via way split by a side street and a point off the straight line.
nodes += b"".join(node(i, i, 0) for i in range(20, 26)) + node(26, 22, 1) + node(27, 21, -1)
ways += way(20, [20, 21]) + way(21, [21, 27, 22, 23]) + way(22, [23, 24])
ways += way(23, [26, 22]) + way(24, [24, 25], **{"access:conditional": "no @ (wet)"})
rels += restriction(102, [20, 21, 22], "no_straight_on")
# Barrier, reverse travel, missing node, bicycle-only contraflow and an isolated loop.
nodes += node(30, 30, 0) + node(31, 31, 0, barrier="bollard") + node(32, 32, 0)
ways += way(30, [30, 31, 32], oneway="-1", **{"oneway:bicycle": "no"})
nodes += b"".join(node(i, i, 0) for i in range(40, 44))
ways += way(40, [40, 41, 999, 42, 43])
nodes += node(50, 50, 0) + node(51, 51, 0) + node(52, 51, 1)
ways += way(50, [50, 51, 52, 50], oneway="-1")
# Two via ways followed by a mandatory exit. Other modes can leave early.
nodes += b"".join(node(i, i, 0) for i in range(60, 65)) + node(65, 62, 1)
ways += way(60, [60, 61]) + way(61, [61, 62]) + way(62, [62, 63])
ways += way(63, [63, 64]) + way(64, [62, 65])
rels += restriction(103, [60, 61, 62, 63], "only_straight_on", **{"except": "bicycle"})
# A node-via U-turn restriction on a single, bidirectional way.
nodes += b"".join(node(i, i, 0) for i in range(70, 73))
ways += way(70, [70, 71, 72], oneway="no")
rels += restriction(104, [70, 71, 70], "no_u_turn", True)
# Distinct nodes with equal coordinates are not a junction.
nodes += node(80, 80, 0) + node(81, 81, 0) + node(82, 81, 0) + node(83, 82, 0)
ways += way(80, [80, 81]) + way(81, [82, 83])

# Destination-only streets can serve a trip endpoint but cannot join two public roads.
nodes += b"".join(node(i, i, 0) for i in range(90, 95))
ways += way(90, [90, 91]) + way(91, [91, 92], access="destination")
ways += way(92, [92, 93], access="destination") + way(93, [93, 94])
# A delivery road and gate, then a private road. Purpose cannot override private.
nodes += node(100, 100, 0) + node(101, 101, 0, barrier="gate", access="delivery")
nodes += node(102, 102, 0) + node(103, 103, 0)
ways += way(100, [100, 101, 102], access="delivery")
ways += way(102, [102, 103], access="private", foot="yes")
# Conditional grants, direction, speed, a node closure and a conditional-only turn.
nodes += b"".join(node(i, i, 0) for i in range(110, 117) if i != 113)
nodes += node(113, 113, 0, barrier="gate", **{"access:conditional": "no @ (wet)"})
ways += way(110, [110, 111], access="no", **{
    "access:conditional": "yes @ (Mo-Fr 08:00-17:00); no @ (Mo 12:00-13:00)"})
ways += way(111, [111, 112], **{"oneway:conditional": "no @ (wet)",
                                "maxspeed:conditional": "10 @ (wet)"})
ways += way(112, [112, 113, 114]) + way(114, [114, 115]) + way(115, [115, 116])
rels += restriction(105, [114, 115, 115], None, True,
                    **{"restriction:conditional": "no_straight_on @ (wet)"})

header = blob(b"OSMHeader", field(4, b"OsmSchema-V0.6"))
table = field(1, b"".join(field(1, s.encode()) for s in strings))
data = blob(b"OSMData", table + field(2, ways) + field(2, rels) + field(2, nodes))
Path(__file__).with_name("streets.osm.pbf").write_bytes(header + data)
