// SPDX-License-Identifier: GPL-3.0-or-later

//go:build linux

package unitsfunc

import (
	"bufio"
	"bytes"
	"encoding/binary"
	"fmt"
	"net"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"testing"

	"github.com/godbus/dbus/v5"
	"github.com/stretchr/testify/require"
)

// fakeUnit is a unit of the fake systemd. Units without properties get an error reply, as if they were gone.
type fakeUnit struct {
	listedUnit
	props map[string]dbus.Variant
}

type fakeSystemd struct {
	units []fakeUnit

	silentAuth    bool // accept connections, but answer nothing
	silentMethod  string
	listError     string // the D-Bus error of ListUnits
	propertyError string // the D-Bus error of every Get
	closeAfter    int    // close the connection after this many calls

	mu    sync.Mutex
	calls []string
	flags []dbus.Flags
	conns []net.Conn
	open  sync.WaitGroup
}

// start serves a system bus on a Unix socket. The tests that use it set the environment, so they are not parallel.
func (s *fakeSystemd) start(t testing.TB) {
	t.Helper()
	path := filepath.Join(t.TempDir(), "bus")
	t.Setenv(busAddressEnv, "unix:path="+path)
	s.listen(t, path)
}

func (s *fakeSystemd) listen(t testing.TB, path string) {
	ln, err := net.Listen("unix", path)
	require.NoError(t, err)
	t.Cleanup(func() {
		_ = ln.Close()
		s.mu.Lock()
		for _, conn := range s.conns {
			_ = conn.Close()
		}
		s.mu.Unlock()
		s.open.Wait()
	})
	s.open.Go(func() {
		for {
			conn, err := ln.Accept()
			if err != nil {
				return
			}
			s.mu.Lock()
			s.conns = append(s.conns, conn)
			s.mu.Unlock()
			s.open.Go(func() {
				defer conn.Close()
				s.serve(conn)
			})
		}
	})
}

func (s *fakeSystemd) recorded() ([]string, []dbus.Flags) {
	s.mu.Lock()
	defer s.mu.Unlock()
	return append([]string(nil), s.calls...), append([]dbus.Flags(nil), s.flags...)
}

func (s *fakeSystemd) serve(conn net.Conn) {
	r := bufio.NewReader(conn)
	if s.silentAuth {
		_, _ = r.ReadByte()
		_, _ = r.Peek(1 << 12)
		return
	}
	if !authenticate(conn, r) {
		return
	}
	for n := uint32(1); ; n++ {
		call, err := dbus.DecodeMessage(r)
		if err != nil {
			return
		}
		member := fmt.Sprint(call.Headers[dbus.FieldMember].Value())
		path, _ := call.Headers[dbus.FieldPath].Value().(dbus.ObjectPath)
		s.mu.Lock()
		s.calls = append(s.calls, strings.TrimSpace(fmt.Sprint(member, " ", path, " ", strings.Trim(fmt.Sprint(call.Body), "[]"))))
		s.flags = append(s.flags, call.Flags)
		closing := s.closeAfter != 0 && len(s.calls) >= s.closeAfter
		s.mu.Unlock()
		if closing {
			return
		}
		if member == s.silentMethod {
			continue
		}

		var buf bytes.Buffer
		if err := s.answer(call, member, path).EncodeTo(&buf, binary.LittleEndian); err != nil {
			return
		}
		// libsystemd refuses messages without a serial number, which the library sets only on its own connections.
		binary.LittleEndian.PutUint32(buf.Bytes()[8:], n)
		if _, err := conn.Write(buf.Bytes()); err != nil {
			return
		}
	}
}

func (s *fakeSystemd) answer(call *dbus.Message, member string, path dbus.ObjectPath) *dbus.Message {
	reply := &dbus.Message{
		Type:    dbus.TypeMethodReply,
		Headers: map[dbus.HeaderField]dbus.Variant{dbus.FieldReplySerial: dbus.MakeVariant(call.Serial())},
	}
	fail := func(name string) {
		reply.Type = dbus.TypeError
		reply.Headers[dbus.FieldErrorName] = dbus.MakeVariant(name)
		reply.Body = []any{"the fake systemd refuses"}
	}

	switch member {
	case "Hello":
		reply.Body = []any{":1.1"}
	case "ListUnits":
		units := make([]listedUnit, 0, len(s.units))
		for _, u := range s.units {
			units = append(units, u.listedUnit)
		}
		reply.Body = []any{units}
		if s.listError != "" {
			fail(s.listError)
		}
	case "Get":
		iface, name := call.Body[0].(string), call.Body[1].(string)
		value, errName := s.property(path, iface, name)
		reply.Body = []any{value}
		if errName != "" {
			fail(errName)
		}
	default:
		fail("org.freedesktop.DBus.Error.UnknownMethod")
	}
	reply.Headers[dbus.FieldSignature] = dbus.MakeVariant(dbus.SignatureOf(reply.Body...))
	return reply
}

// property returns a property or the name of the D-Bus error, as systemd does.
func (s *fakeSystemd) property(path dbus.ObjectPath, iface, name string) (dbus.Variant, string) {
	if s.propertyError != "" {
		return dbus.Variant{}, s.propertyError
	}
	i := slices.IndexFunc(s.units, func(u fakeUnit) bool { return u.Path == path })
	if i < 0 || s.units[i].props == nil {
		return dbus.Variant{}, "org.freedesktop.DBus.Error.UnknownObject"
	}
	owner := "Unit"
	if name == "Type" || name == "Result" {
		owner = strings.TrimPrefix(filepath.Ext(s.units[i].ID), ".")
	}
	if !strings.EqualFold(iface, "org.freedesktop.systemd1."+owner) {
		return dbus.Variant{}, "org.freedesktop.DBus.Error.UnknownInterface"
	}
	value, ok := s.units[i].props[name]
	if !ok {
		return dbus.Variant{}, "org.freedesktop.DBus.Error.UnknownProperty"
	}
	return value, ""
}

// authenticate is the server side of https://dbus.freedesktop.org/doc/dbus-specification.html#auth-protocol.
func authenticate(conn net.Conn, r *bufio.Reader) bool {
	if b, err := r.ReadByte(); err != nil || b != 0 {
		return false
	}
	for {
		line, err := r.ReadString('\n')
		if err != nil {
			return false
		}
		var reply string
		switch line = strings.TrimSpace(line); {
		case line == "AUTH":
			reply = "REJECTED EXTERNAL"
		case line == "AUTH EXTERNAL":
			reply = "DATA"
		case strings.HasPrefix(line, "DATA"), strings.HasPrefix(line, "AUTH EXTERNAL "):
			reply = "OK 0123456789abcdef0123456789abcdef"
		case line == "BEGIN":
			return true
		default:
			reply = "ERROR"
		}
		if _, err := conn.Write([]byte(reply + "\r\n")); err != nil {
			return false
		}
	}
}
