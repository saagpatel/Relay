package main

import (
	"bytes"
	"context"
	"encoding/binary"
	"encoding/hex"
	"errors"
	"net"
	"net/netip"
	"strings"
	"testing"
	"time"
)

func mustHex(t testing.TB, text string) []byte {
	t.Helper()
	raw, err := hex.DecodeString(text)
	if err != nil {
		t.Fatal(err)
	}
	return raw
}

// The transaction number, addresses and encoded values come from the published
// test vectors for STUN (RFC 5769, sections 2.2 and 2.3).
const stunVectorRequest = "00010000" + "2112a442" + "b7e7a701bc34d686fa87dfae"

func TestStunReplyMatchesPublishedVectors(t *testing.T) {
	tests := []struct{ name, from, attribute string }{
		{"IPv4", "192.0.2.1:32853", "0020" + "0008" + "0001a147" + "e112a643"},
		{"IPv4 on an IPv6 socket", "[::ffff:192.0.2.1]:32853", "0020" + "0008" + "0001a147" + "e112a643"},
		{"IPv6", "[2001:db8:1234:5678:11:2233:4455:6677]:32853", "0020" + "0014" + "0002a147" + "0113a9faa5d3f179bc25f4b5bed2b9d9"},
	}
	for _, test := range tests {
		t.Run(test.name, func(t *testing.T) {
			request := mustHex(t, stunVectorRequest)
			got := stunReply(request, netip.MustParseAddrPort(test.from))
			if len(got) < stunHeaderBytes {
				t.Fatalf("no usable reply: %x", got)
			}
			if head := mustHex(t, "0101"); !bytes.Equal(got[:2], head) {
				t.Fatalf("expected a success reply, got %x", got[:2])
			}
			if size := int(binary.BigEndian.Uint16(got[2:])); size != len(got)-stunHeaderBytes {
				t.Fatalf("reply says %d bytes follow, %d do", size, len(got)-stunHeaderBytes)
			}
			if !bytes.Equal(got[4:20], request[4:20]) {
				t.Fatal("reply must repeat the cookie and the request's number")
			}
			if want := mustHex(t, test.attribute); !bytes.Equal(got[20:], want) {
				t.Fatalf("address attribute:\n got %x\nwant %x", got[20:], want)
			}
			if !bytes.Equal(request, mustHex(t, stunVectorRequest)) {
				t.Fatal("the request was changed")
			}
		})
	}
}

func TestStunReplyIgnoresEverythingElse(t *testing.T) {
	from := netip.MustParseAddrPort("192.0.2.1:32853")
	tests := map[string]string{
		"empty":                 "",
		"cut short":             stunVectorRequest[:38],
		"wrong cookie":          "00010000" + "2112a443" + "b7e7a701bc34d686fa87dfae",
		"a reply":               "01010000" + "2112a442" + "b7e7a701bc34d686fa87dfae",
		"another method":        "00030000" + "2112a442" + "b7e7a701bc34d686fa87dfae",
		"length too long":       "00010008" + "2112a442" + "b7e7a701bc34d686fa87dfae" + "00000000",
		"length too short":      "00010000" + "2112a442" + "b7e7a701bc34d686fa87dfae" + "00000000",
		"length not a multiple": "00010002" + "2112a442" + "b7e7a701bc34d686fa87dfae" + "0000",
		"a QUIC packet":         "c000000001" + "08b7e7a701bc34d686" + "00004482" + "00000000000000000000",
	}
	for name, packet := range tests {
		if got := stunReply(mustHex(t, packet), from); got != nil {
			t.Errorf("%s: expected silence, got %x", name, got)
		}
	}
	if stunReply(mustHex(t, stunVectorRequest), netip.AddrPort{}) != nil {
		t.Error("a packet without a source must get no reply")
	}
}

func FuzzStunReply(f *testing.F) {
	f.Add(mustHex(f, stunVectorRequest))
	f.Add([]byte{0, 1, 0, 0})
	from := netip.MustParseAddrPort("[2001:db8::1]:443")
	f.Fuzz(func(t *testing.T, packet []byte) {
		if reply := stunReply(packet, from); len(reply) > 44 || (reply != nil && len(packet) < stunHeaderBytes) {
			t.Fatalf("%d bytes for %d", len(reply), len(packet))
		}
	})
}

func TestAddressLimiter(t *testing.T) {
	start := time.Unix(1_800_000_000, 0)
	one, two := netip.MustParseAddr("192.0.2.1"), netip.MustParseAddr("192.0.2.2")
	sameHome := []netip.Addr{netip.MustParseAddr("2001:db8::1"), netip.MustParseAddr("2001:db8::ffff:1")}
	limiter := newAddressLimiter(2, 5)

	ask := func(source netip.Addr, after time.Duration, want bool) {
		t.Helper()
		if got := limiter.allow(source, start.Add(after)); got != want {
			t.Fatalf("%s after %s: allowed %v, want %v", source, after, got, want)
		}
	}
	ask(one, 0, true)
	ask(one, 10*time.Millisecond, true)
	ask(one, 20*time.Millisecond, false)
	ask(two, 20*time.Millisecond, true)
	ask(sameHome[0], 30*time.Millisecond, true)
	ask(sameHome[1], 30*time.Millisecond, true)
	ask(two, 40*time.Millisecond, false) // five replies in all
	ask(one, time.Second, true)
	if len(limiter.bySource) != 1 {
		t.Fatalf("a new window must forget old sources, has %d", len(limiter.bySource))
	}
	if limiter.allow(netip.Addr{}, start.Add(time.Second)) {
		t.Fatal("an unknown source must not be answered")
	}
}

func TestAddressResponderOverRealSockets(t *testing.T) {
	for _, local := range []string{"127.0.0.1:0", "[::1]:0"} {
		t.Run(local, func(t *testing.T) {
			conn, err := net.ListenUDP("udp", net.UDPAddrFromAddrPort(netip.MustParseAddrPort(local)))
			if err != nil {
				t.Skipf("this machine has no %s: %v", local, err)
			}
			ctx, cancel := context.WithCancel(context.Background())
			defer cancel()
			ended := make(chan error, 1)
			go func() { ended <- serveAddresses(ctx, conn, newAddressLimiter(3, 100)) }()

			client, err := net.DialUDP("udp", nil, conn.LocalAddr().(*net.UDPAddr))
			if err != nil {
				t.Fatal(err)
			}
			defer client.Close()
			ask := func(packet []byte) []byte {
				t.Helper()
				if _, err := client.Write(packet); err != nil {
					t.Fatal(err)
				}
				_ = client.SetReadDeadline(time.Now().Add(300 * time.Millisecond))
				reply := make([]byte, 128)
				n, err := client.Read(reply)
				if err != nil {
					return nil
				}
				return reply[:n]
			}

			request := mustHex(t, stunVectorRequest)
			me := client.LocalAddr().(*net.UDPAddr).AddrPort()
			if got, want := ask(request), stunReply(request, me); !bytes.Equal(got, want) {
				t.Fatalf("got %x, want %x", got, want)
			}
			oversized := append(mustHex(t, stunVectorRequest), make([]byte, 600)...)
			binary.BigEndian.PutUint16(oversized[2:], 600)
			if got := ask(oversized); got != nil {
				t.Fatalf("expected silence for an oversized request, got %x", got)
			}
			// The limit here is three answers, and one has been given. All
			// requests go out at once, well inside the same window.
			for range 5 {
				if _, err := client.Write(request); err != nil {
					t.Fatal(err)
				}
			}
			answers := 0
			_ = client.SetReadDeadline(time.Now().Add(300 * time.Millisecond))
			for buffer := make([]byte, 128); ; answers++ {
				if _, err := client.Read(buffer); err != nil {
					break
				}
			}
			if answers != 2 {
				t.Fatalf("expected two more answers before the limit, got %d", answers)
			}

			cancel()
			select {
			case err := <-ended:
				if err != nil {
					t.Fatalf("expected a quiet end, got %v", err)
				}
			case <-time.After(2 * time.Second):
				t.Fatal("the responder did not stop")
			}
		})
	}
}

func TestAddressResponderIsOffWithoutAnAddress(t *testing.T) {
	if err := startAddressResponder(context.Background(), ""); err != nil {
		t.Fatal(err)
	}
	if err := startAddressResponder(context.Background(), "not an address"); err == nil {
		t.Fatal("expected an error for an address that cannot be used")
	}
}

// flakyConn fails the first reads, then delivers one request, then fails for good.
type flakyConn struct {
	failures int
	request  []byte
	replies  int
	closed   bool
}

func (c *flakyConn) ReadFromUDPAddrPort(b []byte) (int, netip.AddrPort, error) {
	if c.failures > 0 || c.request == nil {
		c.failures--
		return 0, netip.AddrPort{}, errors.New("no buffer space available")
	}
	n := copy(b, c.request)
	c.request = nil
	return n, netip.MustParseAddrPort("192.0.2.1:32853"), nil
}

func (c *flakyConn) WriteToUDPAddrPort(b []byte, _ netip.AddrPort) (int, error) {
	c.replies++
	return len(b), nil
}

func (c *flakyConn) Close() error {
	c.closed = true
	return nil
}

func TestAFailedReadDoesNotEndTheService(t *testing.T) {
	conn := &flakyConn{failures: 3, request: mustHex(t, stunVectorRequest)}
	err := serveAddresses(context.Background(), conn, newAddressLimiter(3, 100))
	if conn.replies != 1 {
		t.Fatalf("expected an answer after the failed reads, got %d", conn.replies)
	}
	if err == nil || !strings.Contains(err.Error(), "20 reads in a row failed") {
		t.Fatalf("a socket that keeps failing must be reported, got %v", err)
	}
	if !conn.closed {
		t.Fatal("the port must not stay taken with nobody reading")
	}
}
