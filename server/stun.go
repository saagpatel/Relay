package main

import (
	"context"
	"encoding/binary"
	"errors"
	"fmt"
	"log"
	"net"
	"net/netip"
	"sync"
	"time"
)

// The address responder tells a client which address and port it is seen at,
// in the standard STUN format (RFC 8489). Only the plain Binding request is
// spoken: attributes in a request are ignored, and there is no login.

const (
	stunHeaderBytes     = 20
	stunCookie          = 0x2112A442
	stunBindingRequest  = 0x0001
	stunBindingSuccess  = 0x0101
	stunXorMappedAddr   = 0x0020
	stunMaxRequestBytes = 548 // the largest request STUN allows without knowing the path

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
// request. An answer is at most 44 bytes to a request of at least 20.
func stunReply(packet []byte, from netip.AddrPort) []byte {
	if len(packet) < stunHeaderBytes ||
		binary.BigEndian.Uint16(packet[0:]) != stunBindingRequest ||
		binary.BigEndian.Uint32(packet[4:]) != stunCookie {
		return nil
	}
	body := int(binary.BigEndian.Uint16(packet[2:]))
	if body%4 != 0 || body != len(packet)-stunHeaderBytes || !from.IsValid() {
		return nil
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

	reply := make([]byte, 0, stunHeaderBytes+8+len(address))
	reply = binary.BigEndian.AppendUint16(reply, stunBindingSuccess)
	reply = binary.BigEndian.AppendUint16(reply, uint16(8+len(address)))
	reply = append(reply, packet[4:stunHeaderBytes]...)
	reply = binary.BigEndian.AppendUint16(reply, stunXorMappedAddr)
	reply = binary.BigEndian.AppendUint16(reply, uint16(4+len(address)))
	reply = append(reply, 0, family)
	reply = binary.BigEndian.AppendUint16(reply, from.Port()^uint16(stunCookie>>16))
	return append(reply, address...)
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

// localAddresses returns the addresses to listen on. For "every address" that
// is each one by itself: an answer sent from a socket for all of them can leave
// from another address than the one that was asked, and the client drops it.
func localAddresses(asked *net.UDPAddr) ([]*net.UDPAddr, error) {
	if asked.IP != nil && !asked.IP.IsUnspecified() {
		return []*net.UDPAddr{asked}, nil
	}
	found, err := net.InterfaceAddrs()
	if err != nil {
		return nil, err
	}
	onlyIPv4 := asked.IP.To4() != nil
	var list []*net.UDPAddr
	for _, one := range found {
		network, ok := one.(*net.IPNet)
		if !ok || network.IP.IsLinkLocalUnicast() || (onlyIPv4 && network.IP.To4() == nil) {
			continue
		}
		list = append(list, &net.UDPAddr{IP: network.IP, Port: asked.Port})
	}
	return list, nil
}

// startAddressResponder listens on addr, or does nothing when addr is empty.
// Without a host in addr it listens on every address the machine has now; one
// that appears later needs a restart.
func startAddressResponder(ctx context.Context, addr string) error {
	if addr == "" {
		return nil
	}
	asked, err := net.ResolveUDPAddr("udp", addr)
	if err != nil {
		return err
	}
	addresses, err := localAddresses(asked)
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
	if len(conns) == 0 {
		return errors.New("this machine has no address to listen on")
	}
	log.Printf("Address responder (STUN) listening on udp %s, on %d local addresses", addr, len(conns))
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
