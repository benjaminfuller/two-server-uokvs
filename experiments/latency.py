"""Local timings plus a configurable propagation and aggregate transfer model."""
from dataclasses import dataclass
import math


@dataclass(frozen=True)
class Network:
    rtt_ms: float = 1.0
    gbps: float = 10.0

    def __post_init__(self):
        if not math.isfinite(self.rtt_ms) or self.rtt_ms < 0:
            raise ValueError("RTT must be finite and nonnegative")
        if not math.isfinite(self.gbps) or self.gbps <= 0:
            raise ValueError("link speed must be finite and positive")

    def ms(self, local, trips, size):
        return float(local) + self.rtt_ms * trips + size * 8 / (self.gbps * 1e6)

    def read(self, r):
        return self.ms(r["wall_ms"], float(r.get("passes", 1)),
                       float(r["up_bytes"]) + float(r["down_bytes"]))

    def estimates(self, r):
        n = int(r["batches"])
        rounds = int(r["write_rounds"])
        # Owner submits once per batch and waits for an acknowledgement.
        # Simultaneous server exchanges cost one propagation delay apiece.
        write = self.ms(r["write_ms"], 1 + rounds/(2*n), int(r["write_wire_bytes"])/n)
        read = self.ms(r["read_ms"], 1, int(r["read_wire_bytes"])/n)
        rebuild = self.ms(1000*float(r["rebuild_s"]),
                          int(r["rebuilds"]) + int(r["rebuild_rounds"] or 0)/2,
                          int(r["rebuild_wire_bytes"]))
        return dict(estimated_write_ms=write, estimated_write_with_rebuild_ms=write+rebuild/n,
                    estimated_read_ms=read)

    def note(self):
        return (f"Estimated latency adds {self.rtt_ms:g} ms per round trip and serializes "
                f"aggregate traffic at {self.gbps:g} Gbit/s. Allow one owner round trip per "
                "batch or rebuild, half a round trip per simultaneous server exchange and "
                "one round trip per lookup or DocMap pass. No overlap, queueing or offline "
                "dealer transfers. An asterisk marks a propagation-only adjustment where "
                "traffic was unavailable. Estimates are in milliseconds.")


DEFAULT = Network()


def online(group):
    def total(*keys):
        return sum(int(r[k]) for r in group for k in keys)
    return dict(write_wire_bytes=total("owner_bytes", "control_bytes", "record_bytes", "hint_delta_bytes"),
                read_wire_bytes=total("read_up_bytes", "read_down_bytes"))


def traffic(group):
    """Total online bytes per replay, excluding initialization."""
    first = group[0]
    if first["variant"] == "optimized":
        setup = sum(int(r["setup_owner_bytes"]) + int(r["setup_control_bytes"]) for r in group[1:])
    else:
        # Model a fresh materialized table for each replica and a fresh
        # one-server client hint. Historical runs timed local setup only.
        copies = 1 if first["variant"] in ("one-server", "one-keep") else 2
        setup = sum(copies * (int(r["mu"]) + int(r["aux_rows"])) * int(r["row_bytes"])
                    + int(r["client_state_bytes"]) for r in group[1:])
    return dict(**online(group), rebuild_wire_bytes=setup)
