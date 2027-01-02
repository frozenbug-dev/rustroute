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
                 field(8, zig(round(y * 10000))) + field(9, zig(round(x * 10000))))


def way(n, refs, **attrs):
    pairs = {"highway": "residential", "oneway": "yes", **attrs}
    return field(3, field(1, n) + tags(pairs) + field(8, deltas(refs)))


def ferry(n, refs, **attrs):
    return field(3, field(1, n) + tags({"route": "ferry", **attrs}) + field(8, deltas(refs)))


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

# Directions: a lane-tagged junction, a right-hand roundabout and a fork, all named.
nodes += (node(200, 200, 0) + node(201, 203, 0) + node(202, 203, 3) + node(203, 206, 0) +
          node(204, 203, -3) + node(210, 207, 0) + node(211, 208, 1) + node(212, 209, 0) +
          node(213, 208, -1) + node(214, 208, 3) + node(215, 212, 0) + node(216, 208, -3) +
          node(217, 214, 0) + node(218, 217, 0.5) + node(219, 217, -0.5))
ways += way(200, [200, 201], name="Main Street", lanes="3",
            **{"turn:lanes": "left|through|through;right"})
ways += way(201, [201, 202], name="Left Street") + way(202, [201, 203], name="Main Street")
ways += way(203, [201, 204], name="Right Street")
ways += way(204, [203, 210], name="Main Street")
# Counterclockwise for right-hand traffic: west, south, east, north.
ways += way(208, [210, 213, 212, 211, 210], junction="roundabout", name="Circle")
ways += way(209, [211, 214], name="North Road") + way(210, [212, 215], name="East Road")
ways += way(211, [213, 216], name="South Road")
ways += way(205, [215, 217], name="East Road", **{"turn:lanes": "through|slight_right"})
ways += way(206, [217, 218], name="Upper Fork") + way(207, [217, 219], name="Lower Fork")

# Lane arrows are evidence, not permission: the tagged left lane is banned by a relation,
# and the right turn has no arrow at all.
nodes += (node(230, 230, 0) + node(231, 233, 0) + node(232, 233, 3) + node(233, 236, 0) +
          node(234, 233, -3) + node(235, 236, 3))
ways += way(230, [230, 231], name="West Avenue", **{"turn:lanes": "left|through"})
ways += way(231, [231, 232], name="Gate Lane", oneway="no")
ways += way(232, [231, 233], name="West Avenue") + way(233, [231, 234], name="South Lane")
ways += way(234, [233, 235], name="Loop") + way(235, [235, 232], name="Loop")
rels += restriction(106, [230, 231, 231], "no_left_turn", True)

# Pushing a bike: a short footway between two streets beats a long ride around.
nodes += (node(240, 240, 0) + node(241, 241, 0) + node(242, 242, 0) + node(243, 243, 0) +
          node(244, 241, 3) + node(245, 242, 3))
ways += way(240, [240, 241], name="Push Street", oneway="no")
ways += way(241, [241, 242], highway="footway", oneway="no")
ways += way(242, [242, 243], name="Ride Street", oneway="no")
ways += way(243, [241, 244, 245, 242], name="Long Way", oneway="no")

# Two islands off a port. The car ferry to the first and the passenger line to the second part
# at sea, in node 252.
nodes += (node(250, 250, 0) + node(251, 251, 0) + node(252, 261, 0) + node(253, 271, 0) +
          node(254, 272, 0) + node(255, 261, 10) + node(256, 261, 11))
ways += way(250, [250, 251], name="Quay", oneway="no")
ways += ferry(251, [251, 252], name="Blue Star", motor_vehicle="yes", foot="yes", duration="00:06")
ways += ferry(252, [252, 253], name="Blue Star", motor_vehicle="yes", foot="yes", duration="PT6M")
ways += way(253, [253, 254], name="Island Road", oneway="no")
ways += ferry(254, [252, 255], name="Seagull", foot="yes")
ways += way(255, [255, 256], name="Beach Road", oneway="no")

header = blob(b"OSMHeader", field(4, b"OsmSchema-V0.6"))
table = field(1, b"".join(field(1, s.encode()) for s in strings))
data = blob(b"OSMData", table + field(2, ways) + field(2, rels) + field(2, nodes))
Path(__file__).with_name("streets.osm.pbf").write_bytes(header + data)

# A house with a shop on two floors and a road outside it, all inside one z15 tile.
strings = {"": 0}
nodes = (node(1, 3, 3) + node(2, 4, 3) + node(3, 4, 4) + node(4, 3, 4)
         + node(5, 3.5, 3.5, shop="books", name="Books", level="0;1")
         + node(6, 2, 2) + node(7, 5, 2))
ways = field(3, field(1, 1) + tags({"building": "yes"}) + field(8, deltas([1, 2, 3, 4, 1])))
ways += way(2, [6, 7], name="Main Street", lanes="2")
# Two wings straddle the zero meridian (a tile seam). A split indoor corridor
# joins them at level 1. A clock in the west wing cannot add a sixth floor.
def polygon(n, x, width, **attrs):
    global nodes, ways
    nodes += node(n, x, 6) + node(n+1, x+width, 6) + node(n+2, x+width, 7) + node(n+3, x, 7)
    ways += field(3, field(1, n) + tags(attrs) + field(8, deltas([n, n+1, n+2, n+3, n])))


polygon(10, -3, 2, building="yes", name="West")
polygon(20, 1, 1, building="yes", name="East")
polygon(30, -2.8, .8, indoor="room", level="0;1;2.5")
polygon(40, 1.2, .5, indoor="room", level="-1;0;1")
nodes += node(50, -2, 6.5) + node(51, 0, 6.5) + node(52, 1.5, 6.5)
nodes += node(53, -2, 6.6, amenity="clock", level="6")
ways += way(50, [50, 51], highway="corridor", level="1")
ways += way(51, [52, 51], highway="corridor", level="1")
polygon(60, -2.9, .7, railway="platform", name="Metro", level="-2", layer="-4")
table = field(1, b"".join(field(1, s.encode()) for s in strings))
data = blob(b"OSMData", table + field(2, nodes) + field(2, ways))
Path(__file__).with_name("layers.osm.pbf").write_bytes(header + data)
