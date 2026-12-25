package main

import (
	"bytes"
	"context"
	"encoding/binary"
	"encoding/hex"
	"errors"
	"fmt"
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
		if reply := stunReply(packet, from); reply != nil && (len(packet) < stunHeaderBytes || len(reply) > max(44, len(packet)+12)) {
			t.Fatalf("%d bytes for %d", len(reply), len(packet))
		}
	})
}

func TestAddressLimiter(t *testing.T) {
	const anHour = time.Hour // the window ends only when the test says so
	ask := func(l *addressLimiter, source string, want bool) {
		t.Helper()
		if got := l.allow(netip.MustParseAddr(source)); got != want {
			t.Fatalf("%s: allowed %v, want %v", source, got, want)
		}
	}

	t.Run("each source has its own number", func(t *testing.T) {
		l := newAddressLimiter(2, 100)
		l.window = anHour
		ask(l, "192.0.2.1", true)
		ask(l, "192.0.2.1", true)
		ask(l, "192.0.2.1", false)
		ask(l, "192.0.2.2", true)
		if l.allow(netip.Addr{}) {
			t.Fatal("an unknown source must not be answered")
		}
	})
	t.Run("an IPv6 home is one source", func(t *testing.T) {
		l := newAddressLimiter(2, 100)
		l.window = anHour
		ask(l, "2001:db8:0:1::1", true)
		ask(l, "2001:db8:0:1::ffff:1", true)
		ask(l, "2001:db8:0:1::3", false)
		ask(l, "2001:db8:0:2::1", true)
	})
	t.Run("all sources together have a number too", func(t *testing.T) {
		l := newAddressLimiter(2, 3)
		l.window = anHour
		ask(l, "192.0.2.1", true)
		ask(l, "192.0.2.2", true)
		ask(l, "192.0.2.3", true)
		ask(l, "192.0.2.4", false)
	})
	t.Run("a window that ends forgets its sources, asked again or not", func(t *testing.T) {
		l := newAddressLimiter(1, 100)
		l.window = 20 * time.Millisecond
		ask(l, "192.0.2.1", true)
		kept := func() int {
			l.mu.Lock()
			defer l.mu.Unlock()
			return len(l.bySource)
		}
		for end := time.Now().Add(5 * time.Second); kept() != 0; time.Sleep(5 * time.Millisecond) {
			if time.Now().After(end) {
				t.Fatal("the address was still held after the window")
			}
		}
		ask(l, "192.0.2.1", true)
	})
	t.Run("the end of an old window does not touch the next", func(t *testing.T) {
		l := newAddressLimiter(1, 100)
		l.window = anHour
		ask(l, "192.0.2.1", true)
		l.end(1)
		ask(l, "192.0.2.1", true)
		l.end(1)
		ask(l, "192.0.2.1", false)
	})
}

// A connected client only takes an answer that comes from the address it asked.
func TestAnswersComeFromTheAddressThatWasAsked(t *testing.T) {
	taken, err := net.ListenUDP("udp", &net.UDPAddr{})
	if err != nil {
		t.Fatal(err)
	}
	port := taken.LocalAddr().(*net.UDPAddr).Port
	_ = taken.Close()

	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	if err := startAddressResponder(ctx, fmt.Sprintf(":%d", port)); err != nil {
		t.Fatal(err)
	}
	addresses, err := responderAddresses(fmt.Sprintf(":%d", port))
	if err != nil || len(addresses) == 0 {
		t.Fatalf("no local address to ask: %v", err)
	}
	for _, address := range addresses {
		client, err := net.DialUDP("udp", nil, address)
		if err != nil {
			t.Fatalf("%s: %v", address, err)
		}
		// Ask again after silence, as clients do: a system firewall may hold
		// the first packets to a program it has not seen before.
		answered := false
		for try := 0; try < 20 && !answered; try++ {
			_, _ = client.Write(mustHex(t, stunVectorRequest))
			_ = client.SetReadDeadline(time.Now().Add(500 * time.Millisecond))
			_, err := client.Read(make([]byte, 128))
			answered = err == nil
		}
		if !answered {
			t.Errorf("no answer from %s", address)
		}
		_ = client.Close()
	}
}

func TestWildcardAddresses(t *testing.T) {
	var found []net.Addr
	for _, text := range []string{
		"127.0.0.1/8", "::1/128", "192.0.2.7/24", "2001:db8::7/64",
		"192.0.2.7/32", "2001:db8::7/128", // the same ones on a second interface
		"169.254.10.1/16", "fe80::1/64", // link-local
	} {
		ip, network, err := net.ParseCIDR(text)
		if err != nil {
			t.Fatal(err)
		}
		found = append(found, &net.IPNet{IP: ip, Mask: network.Mask})
	}
	found = append(found, &net.TCPAddr{IP: net.ParseIP("192.0.2.9")})

	tests := []struct{ host, want string }{
		{"", "127.0.0.1:3478 [::1]:3478 192.0.2.7:3478 [2001:db8::7]:3478"},
		{"0.0.0.0", "127.0.0.1:3478 192.0.2.7:3478"},
		{"::", "[::1]:3478 [2001:db8::7]:3478"},
	}
	for _, test := range tests {
		var got []string
		for _, address := range wildcardAddresses(test.host, 3478, found) {
			got = append(got, address.String())
		}
		if strings.Join(got, " ") != test.want {
			t.Errorf("host %q:\n got %s\nwant %s", test.host, strings.Join(got, " "), test.want)
		}
	}
}

func TestResponderAddressesReadsTheSetting(t *testing.T) {
	named, err := responderAddresses("192.0.2.7:3478")
	if err != nil || len(named) != 1 || named[0].String() != "192.0.2.7:3478" {
		t.Fatalf("an address that is named is used as it is, got %v, %v", named, err)
	}
	families := func(setting string) (four, six bool) {
		t.Helper()
		list, err := responderAddresses(setting)
		if err != nil {
			t.Fatal(err)
		}
		for _, address := range list {
			if address.IP.To4() != nil {
				four = true
			} else {
				six = true
			}
		}
		return four, six
	}
	if _, six := families("0.0.0.0:3478"); six {
		t.Error("0.0.0.0 must not open IPv6")
	}
	if four, _ := families("[::]:3478"); four {
		t.Error("[::] must not open IPv4")
	}
}

func TestStunReplyRefusesWhatItDoesNotUnderstand(t *testing.T) {
	from := netip.MustParseAddrPort("192.0.2.1:32853")
	request := func(attributes string) []byte {
		body := mustHex(t, attributes)
		packet := append(mustHex(t, stunVectorRequest), body...)
		binary.BigEndian.PutUint16(packet[2:], uint16(len(body)))
		return packet
	}
	const (
		optional   = "8022" + "0003" + "61626300" // SOFTWARE "abc", padded
		required   = "0003" + "0004" + "00000006" // CHANGE-REQUEST
		alsoNeeded = "0024" + "0004" + "6e7f1eff" // PRIORITY
	)
	if got := stunReply(request(optional), from); len(got) < 2 || !bytes.Equal(got[:2], mustHex(t, "0101")) {
		t.Errorf("an optional attribute must not stop the answer, got %x", got)
	}
	for attributes, unknown := range map[string]string{
		required:                         "000a" + "0002" + "00030000",
		optional + required:              "000a" + "0002" + "00030000",
		required + optional + alsoNeeded: "000a" + "0004" + "00030024",
	} {
		asked := request(attributes)
		got := stunReply(asked, from)
		want := append(mustHex(t, "0111"), 0, byte(8+len(unknown)/2))
		want = append(want, asked[4:20]...)
		want = append(want, mustHex(t, "0009"+"0004"+"00000414"+unknown)...)
		if !bytes.Equal(got, want) {
			t.Errorf("%s:\n got %x\nwant %x", attributes, got, want)
		}
	}
	for _, cut := range []string{"0003" + "0008" + "00000006", "8022" + "0005" + "61626364", "0003ffff"} {
		if got := stunReply(request(cut), from); got != nil {
			t.Errorf("%s runs past the end and must get no reply, got %x", cut, got)
		}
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
			limiter := newAddressLimiter(3, 100)
			limiter.window = time.Minute // longer than the test
			go func() { ended <- serveAddresses(ctx, conn, limiter) }()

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
			for range 2 * stunReadAttempts {
				if _, err := client.Write(oversized); err != nil {
					t.Fatal(err)
				}
			}
			_ = client.SetReadDeadline(time.Now().Add(100 * time.Millisecond))
			if n, err := client.Read(make([]byte, 128)); err == nil {
				t.Fatalf("expected silence for oversized requests, got %d bytes", n)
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
