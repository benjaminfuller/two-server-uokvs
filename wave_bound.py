"""Finite, upward-rounded upper bound on placement-buffer failure in one epoch.
Python 3, standard library. See WAVE_BOUND.md for assumptions and exclusions.
"""
from decimal import Decimal as D, localcontext, ROUND_CEILING
from functools import lru_cache

from math import log1p

Q = 56
K = 31
EPS = D('1e-15')  # per attempt-budget or level bound
GOAL = D(1)/2**40

def power(x, n):
    """Nonnegative base and integer exponent, each product rounded up."""
    assert x >= 0 and n >= 0
    acc = D(1)
    while n:
        if n & 1:
            acc *= x
        n >>= 1
        if n:
            x *= x
    return acc

def minimum_passing(lo, hi, good):
    assert good(hi)
    while lo < hi:
        m = (lo+hi)//2
        if good(m):
            hi = m
        else:
            lo = m+1
    return lo

def attempts(M, n, post, rho):
    # One geometric per net success, grouped upwards in blocks of 1024.
    # z, rho, the block probabilities and the subtractions inside g are exact.
    z = D('1.002')
    def g(p):
        return (1-p)*z/(1-p*z)
    v = power(g(rho), post)
    for start in range(0, n, 1024):
        stop = min(start+1024, n)
        v *= power(g(D(stop-1)/M), stop-start)
    inv = 1/z
    return minimum_passing(0, 100*M, lambda h: v*power(inv,h+1)<=EPS)

def chernoff(count, p, need):
    """Upper bound (1+p(z-1))^count z^(-need), z>=1, optimizing optional."""
    if need <= count*p:
        return D(1)
    if need>count or not p:
        return D(0)
    # Choice of z only. Any fixed z>1 is sufficient for validity.
    z = D(need)/(p*count)
    if z<=1:
        return D(1)
    return power(1+p*(z-1),count)*power(1/z,need)

def repeats(M, h):
    if h<=1:
        return 0
    empty = power(D(M-1)/M,h)
    def good(u):
        if u>=h-1:
            return True
        k = u+1
        if chernoff(M,empty,k+M-h)<=EPS:
            return True
        return h<=M and chernoff(h,D(h-1)/(2*M),k)<=EPS
    return minimum_passing(0,h-1,good)

@lru_cache(None)
def transient(k,a):
    # Stochastic upper bound for movable items at one batch boundary.
    # Keep states 0 through Q and a final absorbing state Q+1.
    dist = [D(1)]+[D(0)]*(Q+1)
    p = a
    for _ in range(256):
        # Rounding p upwards only raises any exact upper tail. Then each
        # nonnegative transition uses an upward-rounded coefficient.
        b = 1-p
        for _ in range(k):
            dist[-1] += dist[-2]*p
            for i in range(Q,0,-1):
                dist[i] = dist[i]*b + dist[i-1]*p
            dist[0] *= b
        p *= a
    # a is exact for our parameters. A union bound covers older cohorts.
    tail = k*p/(1-a)
    for i in range(Q+1,-1,-1):
        tail += dist[i]
        dist[i] = tail
    return dist


@lru_cache(None)
def placement_bound(mu, pct=45):
    """A public load cap and floor(mu/31) post-setup batches."""
    if not (65536 <= mu <= 2**25 and mu & (mu-1) == 0 and 1 <= pct <= 75):
        raise ValueError("Unsupported placement parameters")
    with localcontext() as ctx:
        ctx.prec = 55
        ctx.Emax, ctx.Emin = 1000000000, -1000000000
        ctx.rounding = ROUND_CEILING
        rho = D(pct)/100
        n, batches = mu*pct//100, mu//K
        levels = [attempts(mu, n, batches*K, rho)]
        split = int(-mu*log1p(-float(rho)))
        for _ in range(8):
            first = min(levels[-1], split)
            rest = levels[-1] - first
            suffix = minimum_passing(0, rest, lambda v: chernoff(rest, rho, v+1) <= EPS)
            levels.append(repeats(mu, first) + suffix)
        tail = transient(K, power(rho, 4))
        def risk(q):
            if q < levels[-1]:
                return D(1)
            return min(D(1), 17*EPS + ((n+K-1)//K+batches)*tail[q+1-levels[-1]])
        size = next((q for q in range(Q+1) if risk(q) <= GOAL), None)
        return dict(mu=mu, max_live=n, max_batches=batches, levels=levels,
                    exhausted_reserve=levels[-1], sufficient_slots=size,
                    buffer_56_upper=str(risk(Q)), meets_target=size is not None)


if __name__ == "__main__":
    for exponent in range(16, 26):
        print(placement_bound(2**exponent))
