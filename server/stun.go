package main

import (
	"bytes"
	"context"
	"encoding/binary"
	"errors"
	"fmt"
	"log"
	"net"
	"net/netip"
	"slices"
	"strings"
	"sync"
	"time"
)

// The address responder tells a client which address and port it is seen at,
// in the standard STUN format (RFC 8489). Only the plain Binding request is
// spoken. There is no login, and an attribute that the client requires the
// server to understand is refused, because it understands none.

const (
	stunHeaderBytes     = 20
	stunCookie          = 0x2112A442
	stunBindingRequest  = 0x0001
	stunBindingSuccess  = 0x0101
	stunBindingError    = 0x0111
	stunErrorCode       = 0x0009
	stunUnknownAttrs    = 0x000a
	stunXorMappedAddr   = 0x0020
	stunOptional        = 0x8000 // attributes from here on may be ignored
	stunMaxRequestBytes = 1232   // what fits in every IPv6 packet; IPv4 clients send less

	stunRepliesPerSource = 10   // in each one-second window
	stunRepliesInAll     = 2000 // the same, which also bounds the memory for counting

	stunReadAttempts = 20
	stunRetryPause   = 50 * time.Millisecond
)

// addressLimiter counts replies in windows of one second, so across the edge of
// two windows a source can get twice its number. Senders can be forged, so
// whoever asks too often is dropped without an answer. The addresses are
// forgotten when their window ends, also when nobody asks any more.
type addressLimiter struct {
	perSource, inAll int
	window           time.Duration

	mu       sync.Mutex
	number   uint64 // of the current window; 0 before the first
	open     bool
	replies  int
	bySource map[netip.Prefix]int
}

func newAddressLimiter(perSource, inAll int) *addressLimiter {
	return &addressLimiter{
		perSource: perSource, inAll: inAll, window: time.Second,
		bySource: make(map[netip.Prefix]int),
	}
}

func (l *addressLimiter) allow(source netip.Addr) bool {
	// One home usually holds a whole IPv6 /64, so it counts as one source.
	bits := 32
	if source.Is6() {
		bits = 64
	}
	home, err := source.Prefix(bits)
	if err != nil || !home.IsValid() {
		return false
	}

	l.mu.Lock()
	defer l.mu.Unlock()
	if !l.open {
		l.open = true
		l.number++
		number := l.number
		time.AfterFunc(l.window, func() { l.end(number) })
	}
	if l.replies >= l.inAll || l.bySource[home] >= l.perSource {
		return false
	}
	l.replies++
	l.bySource[home]++
	return true
}

func (l *addressLimiter) end(number uint64) {
	l.mu.Lock()
	defer l.mu.Unlock()
	if l.number == number {
		l.open = false
		l.replies = 0
		clear(l.bySource)
	}
}

// stunReply returns the answer to one packet, or nil if it is not a Binding
// request. An address needs at most 44 bytes and a refusal at most 32 more than
// the request, so neither helps much to flood someone else.
func stunReply(packet []byte, from netip.AddrPort) []byte {
	if len(packet) < stunHeaderBytes ||
		binary.BigEndian.Uint16(packet[0:]) != stunBindingRequest ||
		binary.BigEndian.Uint32(packet[4:]) != stunCookie {
		return nil
	}
	body := packet[stunHeaderBytes:]
	if len(body)%4 != 0 || int(binary.BigEndian.Uint16(packet[2:])) != len(body) || !from.IsValid() {
		return nil
	}
	required, whole := requiredAttributes(body)
	switch {
	case !whole:
		return nil
	case len(required) > 0:
		// Error 420 and which attributes it was about.
		code := append([]byte{0, 0, 4, 20}, "Unknown Attribute"...)
		return stunMessage(stunBindingError, packet,
			stunAttribute(stunErrorCode, code), stunAttribute(stunUnknownAttrs, required))
	}

	// The address is mixed with the cookie and the request's own number, so
	// that routers which rewrite addresses inside packets leave it alone.
	address := from.Addr().Unmap().AsSlice()
	family := byte(1)
	if len(address) == 16 {
		family = 2
	}
	for i := range address {
		address[i] ^= packet[4+i]
	}
	value := binary.BigEndian.AppendUint16([]byte{0, family}, from.Port()^uint16(stunCookie>>16))
	return stunMessage(stunBindingSuccess, packet, stunAttribute(stunXorMappedAddr, append(value, address...)))
}

// requiredAttributes lists the types, two bytes each, of the attributes that
// the client requires the server to understand. It reports false when an
// attribute runs past the end.
func requiredAttributes(body []byte) (types []byte, whole bool) {
	for len(body) > 0 {
		kind, size := binary.BigEndian.Uint16(body), int(binary.BigEndian.Uint16(body[2:]))
		next := 4 + (size+3)/4*4
		if next > len(body) {
			return nil, false
		}
		if kind < stunOptional {
			types = binary.BigEndian.AppendUint16(types, kind)
		}
		body = body[next:]
	}
	return types, true
}

func stunAttribute(kind uint16, value []byte) []byte {
	out := binary.BigEndian.AppendUint16(nil, kind)
	out = binary.BigEndian.AppendUint16(out, uint16(len(value)))
	out = append(out, value...)
	return append(out, make([]byte, (4-len(value)%4)%4)...)
}

func stunMessage(kind uint16, request []byte, attributes ...[]byte) []byte {
	body := bytes.Join(attributes, nil)
	out := binary.BigEndian.AppendUint16(nil, kind)
	out = binary.BigEndian.AppendUint16(out, uint16(len(body)))
	out = append(out, request[4:stunHeaderBytes]...)
	return append(out, body...)
}

// serveAddresses answers until ctx ends, and closes conn. It logs no addresses.
// A single failed read is retried, because it must not end the service for
// everyone.
func serveAddresses(ctx context.Context, conn addressConn, limiter *addressLimiter) error {
	stop := context.AfterFunc(ctx, func() { _ = conn.Close() })
	defer func() {
		stop()
		_ = conn.Close()
	}()

	// Room for any datagram: a system may report one that does not fit as a
	// failed read, and that must not count against the socket.
	packet := make([]byte, 1<<16)
	for failed := 0; ; {
		n, from, err := conn.ReadFromUDPAddrPort(packet)
		if errors.Is(err, net.ErrClosed) {
			return nil
		}
		if err != nil {
			if failed++; failed >= stunReadAttempts {
				return fmt.Errorf("%d reads in a row failed: %w", failed, err)
			}
			time.Sleep(stunRetryPause)
			continue
		}
		failed = 0
		if n > stunMaxRequestBytes {
			continue
		}
		reply := stunReply(packet[:n], from)
		if reply == nil || !limiter.allow(from.Addr().Unmap()) {
			continue
		}
		// A lost answer is like a lost packet: the client asks again.
		_, _ = conn.WriteToUDPAddrPort(reply, from)
	}
}

// addressConn is the part of *net.UDPConn that the responder uses.
type addressConn interface {
	ReadFromUDPAddrPort(b []byte) (int, netip.AddrPort, error)
	WriteToUDPAddrPort(b []byte, addr netip.AddrPort) (int, error)
	Close() error
}

// responderAddresses reads one or more addresses with a comma between them.
// Each must be one that this machine has itself, so not "every address", a
// broadcast or a multicast one. A socket for those can answer from another
// address than the one that was asked, and the client would drop that answer.
func responderAddresses(setting string, own []net.Addr) ([]*net.UDPAddr, error) {
	var list []*net.UDPAddr
	for _, one := range strings.Split(setting, ",") {
		address, err := net.ResolveUDPAddr("udp", strings.TrimSpace(one))
		if err != nil {
			return nil, err
		}
		isOwn := address.IP.IsLoopback() || slices.ContainsFunc(own, func(a net.Addr) bool {
			network, ok := a.(*net.IPNet)
			return ok && network.IP.Equal(address.IP)
		})
		if !isOwn || address.Port == 0 {
			return nil, fmt.Errorf("%q must be an address of this machine with a port, such as 192.0.2.7:3478", one)
		}
		list = append(list, address)
	}
	return list, nil
}

// startAddressResponder listens on the addresses in setting, or does nothing
// when it is empty.
func startAddressResponder(ctx context.Context, setting string) error {
	if setting == "" {
		return nil
	}
	own, err := net.InterfaceAddrs()
	if err != nil {
		return err
	}
	addresses, err := responderAddresses(setting, own)
	if err != nil {
		return err
	}
	var conns []*net.UDPConn
	for _, local := range addresses {
		conn, err := net.ListenUDP("udp", local)
		if err != nil {
			for _, opened := range conns {
				_ = opened.Close()
			}
			return err
		}
		conns = append(conns, conn)
	}
	log.Printf("Address responder (STUN) listening on udp %s", setting)
	limiter := newAddressLimiter(stunRepliesPerSource, stunRepliesInAll)
	for _, conn := range conns {
		go func() {
			if err := serveAddresses(ctx, conn, limiter); err != nil {
				log.Printf("address responder on %s stopped: %v", conn.LocalAddr(), err)
			}
		}()
	}
	return nil
}
