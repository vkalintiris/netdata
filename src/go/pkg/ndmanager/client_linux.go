// SPDX-License-Identifier: GPL-3.0-or-later

package ndmanager

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"runtime"
	"strconv"
	"strings"
	"time"
	"unicode/utf8"

	"golang.org/x/sys/unix"
)

const (
	channelEnv  = "NETDATA_MANAGER_FD"
	programsEnv = "NETDATA_MANAGER_PROGRAMS"

	// maxRequest is what nd-manager accepts; it reads one packet into a buffer of this size.
	maxRequest = 64 << 10
	// answerTimeout bounds a start, from sending the request to the answer. nd-manager answers within milliseconds;
	// this only keeps callers without a deadline from waiting for one that hangs.
	answerTimeout = 10 * time.Second
	// sendRetryInterval is the pause before sending again when the kernel cannot take a request.
	sendRetryInterval = 10 * time.Millisecond
)

var (
	// ErrGone means that nd-manager ended or closed the connection. If the program was running, its fate is unknown.
	ErrGone = errors.New("nd-manager is gone")
	// ErrProtocol means that nd-manager sent something else than the protocol allows.
	ErrProtocol = errors.New("nd-manager broke the protocol")
	// ErrNoAnswer means that nd-manager did not say in time whether it started the program. If it starts the program
	// later, it also stops it, and Process.Wait returns once that is over.
	ErrNoAnswer = errors.New("nd-manager did not answer in time")
)

// RefusedError means that nd-manager did not start the program.
type RefusedError struct {
	Program string
	Reason  string
}

func (e *RefusedError) Error() string {
	return fmt.Sprintf("nd-manager refused to start '%s': %s", e.Program, e.Reason)
}

// Client is this process's channel to nd-manager. It is safe for concurrent use.
type Client struct {
	socket        *os.File
	programs      map[string]bool
	answerTimeout time.Duration
}

// FromEnv takes the channel this process inherited. It returns nil without an error if there is none. Call it once,
// before the process starts any other: it keeps the channel and the variables that describe it from children.
func FromEnv() (*Client, error) {
	value, ok := os.LookupEnv(channelEnv)
	if !ok {
		return nil, nil
	}
	programs := strings.Fields(os.Getenv(programsEnv))
	_ = os.Unsetenv(channelEnv)
	_ = os.Unsetenv(programsEnv)

	fd, err := inheritedChannel(value)
	if err != nil {
		return nil, fmt.Errorf("%s does not name a channel to nd-manager: %w", channelEnv, err)
	}
	c := &Client{
		socket:        os.NewFile(uintptr(fd), "nd-manager"),
		programs:      make(map[string]bool, len(programs)),
		answerTimeout: answerTimeout,
	}
	for _, name := range programs {
		c.programs[name] = true
	}
	return c, nil
}

func inheritedChannel(value string) (int, error) {
	fd, err := strconv.Atoi(value)
	if err != nil {
		return -1, err
	}
	if fd <= unix.Stderr {
		return -1, fmt.Errorf("invalid descriptor %d", fd)
	}
	// The number may be stale and name a descriptor of the Go runtime, which must not be taken over.
	domain, err := unix.GetsockoptInt(fd, unix.SOL_SOCKET, unix.SO_DOMAIN)
	if err != nil {
		return -1, err
	}
	kind, err := unix.GetsockoptInt(fd, unix.SOL_SOCKET, unix.SO_TYPE)
	if err != nil {
		return -1, err
	}
	if domain != unix.AF_UNIX || kind != unix.SOCK_SEQPACKET {
		return -1, fmt.Errorf("descriptor %d is another kind of socket", fd)
	}
	if _, err := unix.FcntlInt(uintptr(fd), unix.F_SETFD, unix.FD_CLOEXEC); err != nil {
		return -1, err
	}
	return fd, nil
}

// Offers reports whether nd-manager starts the named program for this process. A nil Client offers nothing.
func (c *Client) Offers(program string) bool {
	return c != nil && c.programs[program]
}

// Request describes a program to start.
type Request struct {
	// Program is a name nd-manager offers. Its path, user, capabilities and environment come from nd-manager, which
	// also takes those of the caller's NETDATA_* variables its policy lists for the program.
	Program string
	Args    []string
	// The caller keeps its files and may close them once Start returns. All three are required.
	Stdin  *os.File
	Stdout *os.File
	Stderr *os.File
	// ExtraFiles become descriptors 3 and upwards of the program, if the policy allows it that many.
	ExtraFiles []*os.File
}

type requestMessage struct {
	Program string            `json:"program"`
	Args    []string          `json:"args,omitempty"`
	Env     map[string]string `json:"env,omitempty"`
}

// Start asks nd-manager to start a program. It returns once the request is sent: Process.Started waits for the answer.
// ctx bounds only the sending; end the program with Process.Stop.
func (c *Client) Start(ctx context.Context, req Request) (*Process, error) {
	data, err := req.encode()
	if err != nil {
		return nil, fmt.Errorf("ask nd-manager for '%s': %w", req.Program, err)
	}
	files := append([]*os.File{req.Stdin, req.Stdout, req.Stderr, nil}, req.ExtraFiles...)
	ours, theirs, err := statusSocket()
	if err != nil {
		return nil, fmt.Errorf("ask nd-manager for '%s': %w", req.Program, err)
	}
	// Only nd-manager may hold the other end, or its death would go unnoticed.
	defer theirs.Close()
	files[3] = theirs

	deadline := time.Now().Add(c.answerTimeout)
	if err := c.send(ctx, data, files, deadline); err != nil {
		_ = ours.Close()
		return nil, fmt.Errorf("ask nd-manager for '%s': %w", req.Program, err)
	}
	return follow(req.Program, ours, deadline), nil
}

func (r *Request) encode() ([]byte, error) {
	if r.Stdin == nil || r.Stdout == nil || r.Stderr == nil {
		return nil, errors.New("stdin, stdout and stderr are required")
	}
	for i, arg := range r.Args {
		// JSON cannot carry it, and encoding/json would silently replace it.
		if !utf8.ValidString(arg) {
			return nil, fmt.Errorf("argument %d is not valid UTF-8", i+1)
		}
	}
	data, err := json.Marshal(requestMessage{
		Program: r.Program,
		Args:    r.Args,
		Env:     environment(),
	})
	if err != nil {
		return nil, err
	}
	if len(data) > maxRequest {
		return nil, fmt.Errorf("the arguments and the NETDATA_* variables need %d bytes, more than the %d it accepts",
			len(data), maxRequest)
	}
	return data, nil
}

// environment returns every variable the policy could let through; callers cannot know the list of a program.
func environment() map[string]string {
	env := make(map[string]string)
	for _, entry := range os.Environ() {
		name, value, _ := strings.Cut(entry, "=")
		// One value JSON cannot carry must not prevent every start.
		if strings.HasPrefix(name, "NETDATA_") && utf8.ValidString(entry) {
			env[name] = value
		}
	}
	return env
}

func statusSocket() (ours, theirs *os.File, err error) {
	fds, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_STREAM|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		return nil, nil, os.NewSyscallError("socketpair", err)
	}
	// Reading a blocking descriptor would take a thread for each program.
	if err := unix.SetNonblock(fds[0], true); err != nil {
		_ = unix.Close(fds[0])
		_ = unix.Close(fds[1])
		return nil, nil, os.NewSyscallError("fcntl", err)
	}
	return os.NewFile(uintptr(fds[0]), "nd-manager status"), os.NewFile(uintptr(fds[1]), "nd-manager status"), nil
}

// send delivers one request. Each sendmsg is a whole packet, so concurrent calls need no lock.
func (c *Client) send(ctx context.Context, data []byte, files []*os.File, deadline time.Time) error {
	fds := make([]int, len(files))
	for i, f := range files {
		// Like os/exec, this puts pipes into blocking mode, which programs expect of their stdio.
		fds[i] = int(f.Fd())
	}
	defer runtime.KeepAlive(files)
	rights := unix.UnixRights(fds...)
	socket := int(c.socket.Fd())
	defer runtime.KeepAlive(c)
	for {
		if err := ctx.Err(); err != nil {
			return err
		}
		err := unix.Sendmsg(socket, data, rights, nil, unix.MSG_NOSIGNAL|unix.MSG_DONTWAIT)
		switch {
		case err == nil:
			return nil
		case errors.Is(err, unix.EINTR):
			continue
		case errors.Is(err, unix.EAGAIN), errors.Is(err, unix.ENOBUFS), errors.Is(err, unix.ETOOMANYREFS):
			// The queue is full, the kernel is out of buffers, or too many descriptors are in transit.
		case errors.Is(err, unix.EPIPE), errors.Is(err, unix.ECONNRESET):
			return ErrGone
		default:
			return os.NewSyscallError("sendmsg", err)
		}
		if !time.Now().Before(deadline) {
			return fmt.Errorf("%w: cannot send the request: %w", ErrNoAnswer, err)
		}
		select {
		case <-ctx.Done():
		case <-time.After(sendRetryInterval):
		}
	}
}

// CloseForTests closes the channel, so that a test does not leak it. A process has no use for that: the channel ends
// with it.
func (c *Client) CloseForTests() { _ = c.socket.Close() }

// SetAnswerTimeoutForTests changes how long a start may take. Do not call it while one is under way.
func (c *Client) SetAnswerTimeoutForTests(d time.Duration) { c.answerTimeout = d }
