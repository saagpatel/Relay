package main

import (
	"fmt"
	"log"
	"net/http"
	"net/netip"
	"slices"
	"strings"
)

// Behind a reverse proxy every connection comes from the proxy. This file finds
// the client's address in X-Forwarded-For, but only when the connection comes
// from a proxy that the operator named. Anybody can send that header.

const forwardedForHeader = "X-Forwarded-For"

// maxForwardedEntry is more than the longest IPv6 address with zone, brackets
// and port needs.
const maxForwardedEntry = 80

// noAddress is what a client hears when the server knows only the proxy. No
// client can take it for the outside address of the other side.
var noAddress = netip.IPv4Unspecified().String()

// notOutside are ranges that nobody on the internet can be reached at, beyond
// those that netip knows as private, loopback, link-local or multicast.
var notOutside = []netip.Prefix{
	netip.MustParsePrefix("0.0.0.0/8"),
	netip.MustParsePrefix("100.64.0.0/10"), // shared by a provider
	netip.MustParsePrefix("192.0.0.0/24"),
	netip.MustParsePrefix("198.18.0.0/15"),
	netip.MustParsePrefix("240.0.0.0/4"),
	netip.MustParsePrefix("2001::/32"), // Teredo, holds an IPv4 address
	netip.MustParsePrefix("2002::/16"), // 6to4, the same
}

var ipv6Internet = netip.MustParsePrefix("2000::/3")

// trustedProxies are the networks whose X-Forwarded-For is believed.
type trustedProxies []netip.Prefix

// parseTrustedProxies reads addresses and networks with commas between them.
// Empty means that no proxy is trusted.
func parseTrustedProxies(setting string) (trustedProxies, error) {
	if strings.TrimSpace(setting) == "" {
		return nil, nil
	}
	var list trustedProxies
	for _, one := range strings.Split(setting, ",") {
		network, err := parseNetwork(strings.TrimSpace(one))
		if err != nil {
			return nil, err
		}
		list = append(list, network)
	}
	return list, nil
}

func parseNetwork(text string) (netip.Prefix, error) {
	fail := func(why string) (netip.Prefix, error) {
		return netip.Prefix{}, fmt.Errorf("%q %s", text, why)
	}
	const wanted = "must be an IP address or a network, such as 127.0.0.1 or 10.0.0.0/24"
	if !strings.Contains(text, "/") {
		address, err := netip.ParseAddr(text)
		if err != nil || address.Zone() != "" || address.IsUnspecified() {
			return fail(wanted)
		}
		address = address.Unmap()
		return netip.PrefixFrom(address, address.BitLen()), nil
	}
	network, err := netip.ParsePrefix(text)
	if err != nil {
		return fail(wanted)
	}
	if network.Addr().Is4In6() {
		return fail("must be written as an IPv4 network, without ::ffff:")
	}
	if network.Bits() == 0 {
		return fail("would trust everybody; name only your own proxies")
	}
	if network != network.Masked() {
		return fail(fmt.Sprintf("is not the start of a network; %s is", network.Masked()))
	}
	return network, nil
}

func (t trustedProxies) contains(address netip.Addr) bool {
	address = plain(address)
	return slices.ContainsFunc(t, func(p netip.Prefix) bool { return p.Contains(address) })
}

// plain drops the zone and the IPv6 wrapping of an IPv4 address.
func plain(address netip.Addr) netip.Addr {
	return address.Unmap().WithZone("")
}

// forwardedInfo says where a client behind a trusted proxy is. It is nil when
// the connection does not come from one. Then the address of the connection is
// the client's own, and the header means nothing.
func (s *Server) forwardedInfo(r *http.Request) *PeerInfo {
	remote, err := netip.ParseAddrPort(r.RemoteAddr)
	if err != nil || !s.proxies.contains(remote.Addr()) {
		return nil
	}
	address, ok := s.proxies.client(r.Header.Values(forwardedForHeader))
	if !ok {
		s.noForwarded.Do(func() {
			log.Printf("a trusted proxy named no outside address for a client in %s; such clients count as unknown (logged once)", forwardedForHeader)
		})
		return &PeerInfo{PublicIP: noAddress}
	}
	return &PeerInfo{PublicIP: address.String()}
}

// client reads the header from the right. Each proxy adds the address that it
// was called from at the right end, so entries count for as long as trusted
// proxies wrote them. The first one that is not a trusted proxy is the client,
// and everything to the left of it is only what the client says.
func (t trustedProxies) client(lines []string) (netip.Addr, bool) {
	for _, line := range slices.Backward(lines) {
		for more := true; more; {
			entry := line
			if comma := strings.LastIndexByte(line, ','); comma >= 0 {
				line, entry = line[:comma], line[comma+1:]
			} else {
				more = false
			}
			address, ok := parseForwarded(entry)
			if !ok {
				return netip.Addr{}, false
			}
			if !t.contains(address) {
				return address, isOutside(address)
			}
		}
	}
	return netip.Addr{}, false
}

// parseForwarded reads an address, also in brackets or with a port. The port is
// dropped: it is that of a TCP connection, and no client can be reached there.
func parseForwarded(entry string) (netip.Addr, bool) {
	entry = strings.TrimSpace(entry)
	if len(entry) > maxForwardedEntry {
		return netip.Addr{}, false
	}
	if withPort, err := netip.ParseAddrPort(entry); err == nil {
		return plain(withPort.Addr()), true
	}
	if inner, ok := strings.CutPrefix(entry, "["); ok {
		if entry, ok = strings.CutSuffix(inner, "]"); !ok {
			return netip.Addr{}, false
		}
	}
	address, err := netip.ParseAddr(entry)
	return plain(address), err == nil
}

// isOutside tells whether the address can be somebody's on the internet. A
// private one is more likely a proxy that is missing in the setting.
func isOutside(address netip.Addr) bool {
	return address.IsGlobalUnicast() && !address.IsPrivate() &&
		(address.Is4() || ipv6Internet.Contains(address)) &&
		!slices.ContainsFunc(notOutside, func(p netip.Prefix) bool { return p.Contains(address) })
}

// forwardedPeerInfo is buildPeerInfo for a client behind a trusted proxy. The
// only port is the one that the client registered for QUIC, and it means
// nothing without an address.
func forwardedPeerInfo(p *Peer) *PeerInfo {
	info := *p.Forwarded
	if p.Info != nil {
		info.LocalIP, info.LocalPort = p.Info.LocalIP, p.Info.LocalPort
		if info.PublicIP != noAddress {
			info.PublicPort = p.Info.LocalPort
		}
	}
	return &info
}
