// SPDX-License-Identifier: GPL-3.0-or-later

// Package ndmanagertest provides a fake nd-manager for tests of programs that use package ndmanager.
//
// A test either answers each request itself, with Accept and the methods of Request, or lets Serve run real programs
// as nd-manager would, without changing their user or capabilities.
package ndmanagertest

import (
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"os/exec"
	"runtime"
	"slices"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"testing"
	"time"

	"github.com/stretchr/testify/require"
	"golang.org/x/sys/unix"

	"github.com/netdata/netdata/go/plugins/pkg/ndmanager"
)

const (
	waitTimeout = 5 * time.Second
	// stopGrace is how long Serve lets a stopped program run before it kills it.
	stopGrace = 300 * time.Millisecond
	// requestFiles is how many descriptors every request has: stdio and the status socket.
	requestFiles = 4
	maxFiles     = requestFiles + 8
)

// Manager is the nd-manager end of a channel.
type Manager struct {
	conn    *net.UnixConn
	serving sync.WaitGroup
}

// New returns a fake manager and the client of a process it offers programs to. The manager dies when the test ends.
func New(t testing.TB, programs ...string) (*Manager, *ndmanager.Client) {
	t.Helper()
	fds, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_SEQPACKET|unix.SOCK_CLOEXEC, 0)
	require.NoError(t, err)
	file := os.NewFile(uintptr(fds[0]), "manager")
	conn, err := net.FileConn(file)
	require.NoError(t, err)
	require.NoError(t, file.Close())

	require.NoError(t, os.Setenv("NETDATA_MANAGER_FD", strconv.Itoa(fds[1])))
	require.NoError(t, os.Setenv("NETDATA_MANAGER_PROGRAMS", strings.Join(programs, " ")))
	client, err := ndmanager.FromEnv()
	require.NoError(t, err)
	m := &Manager{
		conn: conn.(*net.UnixConn),
	}
	t.Cleanup(func() {
		m.Die()
		client.CloseForTests()
	})
	return m, client
}

// Die closes the channel, with every request that was not accepted, and waits for the programs of Serve.
func (m *Manager) Die() {
	_ = m.conn.Close()
	m.serving.Wait()
}

// Accept returns the next request.
func (m *Manager) Accept(t testing.TB) *Request {
	t.Helper()
	require.NoError(t, m.conn.SetReadDeadline(time.Now().Add(waitTimeout)))
	req, err := m.accept()
	require.NoError(t, err)
	t.Cleanup(req.Close)
	return req
}

func (m *Manager) accept() (*Request, error) {
	data := make([]byte, 64<<10+1)
	control := make([]byte, unix.CmsgSpace(4*maxFiles))
	n, controlLen, _, _, err := m.conn.ReadMsgUnix(data, control)
	if err != nil {
		return nil, err
	}
	if n == 0 {
		return nil, io.EOF
	}
	messages, err := unix.ParseSocketControlMessage(control[:controlLen])
	if err != nil || len(messages) != 1 {
		return nil, fmt.Errorf("a request with %d control messages: %w", len(messages), err)
	}
	fds, err := unix.ParseUnixRights(&messages[0])
	if err != nil {
		return nil, err
	}
	var files []*os.File
	for _, fd := range fds {
		unix.CloseOnExec(fd)
		files = append(files, os.NewFile(uintptr(fd), "received"))
	}
	if len(files) < requestFiles {
		return nil, fmt.Errorf("a request with %d descriptors", len(files))
	}
	req := &Request{
		Files:  slices.Delete(slices.Clone(files), requestFiles-1, requestFiles),
		status: files[requestFiles-1],
	}
	return req, json.Unmarshal(data[:n], req)
}

// Request is what a client asked for.
type Request struct {
	Program string            `json:"program"`
	Args    []string          `json:"args"`
	Env     map[string]string `json:"env"`
	// Files are the program's descriptors from 0 upwards.
	Files []*os.File `json:"-"`

	status *os.File
}

// Send writes data to the client as is.
func (r *Request) Send(data string) { _, _ = r.status.WriteString(data) }

// Started tells the client that its program runs.
func (r *Request) Started() { r.Send(`{"started":{"pid":4194304}}` + "\n") }

// Refused tells the client that its program was not started.
func (r *Request) Refused(reason string) {
	line, _ := json.Marshal(map[string]any{"refused": map[string]string{"reason": reason}})
	r.Send(string(line) + "\n")
}

// Exited tells the client how its program ended.
func (r *Request) Exited(status syscall.WaitStatus) {
	r.Send(fmt.Sprintf(`{"exited":{"wait_status":%d}}`+"\n", status))
}

// StopRequested reports whether the client has asked to stop the program.
func (r *Request) StopRequested() bool {
	fds := []unix.PollFd{{Fd: int32(r.status.Fd()), Events: unix.POLLIN | unix.POLLRDHUP}}
	n, _ := unix.Poll(fds, 0)
	return n > 0
}

// WaitStop waits until the client asks to stop the program.
func (r *Request) WaitStop(t testing.TB) {
	t.Helper()
	require.Eventually(t, r.StopRequested, waitTimeout, time.Millisecond, "the client did not ask to stop the program")
}

// Close drops the request with everything that came with it, as the death of the manager would.
func (r *Request) Close() {
	r.closeFiles()
	_ = r.status.Close()
}

func (r *Request) closeFiles() {
	for _, f := range r.Files {
		_ = f.Close()
	}
}

// Serve runs what the client asks for until the manager dies: the program at paths[name], in a session of its own,
// with this process's environment. It refuses other names.
func (m *Manager) Serve(paths map[string]string) {
	m.serving.Go(func() {
		for {
			_ = m.conn.SetReadDeadline(time.Time{})
			req, err := m.accept()
			if err != nil {
				return
			}
			m.serving.Go(func() {
				defer req.Close()
				if path, ok := paths[req.Program]; ok {
					req.run(path)
				} else {
					req.Refused(fmt.Sprintf("unknown program '%s'", req.Program))
				}
			})
		}
	})
}

func (r *Request) run(path string) {
	cmd := exec.Command(path, r.Args...)
	cmd.Stdin, cmd.Stdout, cmd.Stderr, cmd.ExtraFiles = r.Files[0], r.Files[1], r.Files[2], r.Files[3:]
	cmd.SysProcAttr = &syscall.SysProcAttr{Setsid: true}
	err := cmd.Start()
	r.closeFiles()
	if err != nil {
		r.Refused(fmt.Sprintf("cannot start '%s': %v", r.Program, err))
		return
	}
	r.Send(fmt.Sprintf(`{"started":{"pid":%d}}`+"\n", cmd.Process.Pid))

	// The group is signaled only until the leader is reaped, so its number cannot have been reused.
	group := cmd.Process.Pid
	exited := make(chan struct{})
	stopperDone := make(chan struct{})
	go func() {
		defer close(stopperDone)
		var kill <-chan time.Time
		for tick := time.Tick(2 * time.Millisecond); ; {
			select {
			case <-exited:
				return
			case <-kill:
				_ = unix.Kill(-group, unix.SIGKILL)
				return
			case <-tick:
				if kill == nil && r.StopRequested() {
					_ = unix.Kill(-group, unix.SIGTERM)
					kill = time.After(stopGrace)
				}
			}
		}
	}()
	for {
		err := unix.Waitid(unix.P_PID, group, nil, unix.WEXITED|unix.WNOWAIT, nil)
		if !errors.Is(err, unix.EINTR) {
			break
		}
	}
	close(exited)
	<-stopperDone
	_ = unix.Kill(-group, unix.SIGKILL)
	_ = cmd.Wait()
	r.Exited(cmd.ProcessState.Sys().(syscall.WaitStatus))
}

// CheckLeaks fails the test if it leaves descriptors or goroutines behind. Call it before anything that has a cleanup.
func CheckLeaks(t testing.TB) {
	t.Helper()
	// The runtime opens descriptors of its own with the first pipe.
	r, w, err := os.Pipe()
	require.NoError(t, err)
	_, _ = r.Close(), w.Close()
	files, goroutines := openFiles(), runtime.NumGoroutine()
	t.Cleanup(func() {
		for deadline := time.Now().Add(waitTimeout); ; time.Sleep(5 * time.Millisecond) {
			nowFiles, nowGoroutines := openFiles(), runtime.NumGoroutine()
			if len(nowFiles) <= len(files) && nowGoroutines <= goroutines {
				return
			}
			if time.Now().After(deadline) {
				stacks := make([]byte, 1<<20)
				stacks = stacks[:runtime.Stack(stacks, true)]
				t.Errorf("leaked: descriptors %v, before %v; %d goroutines, before %d\n%s",
					nowFiles, files, nowGoroutines, goroutines, stacks)
				return
			}
		}
	})
}

func openFiles() []string {
	var files []string
	entries, _ := os.ReadDir("/proc/self/fd")
	for _, entry := range entries {
		if target, err := os.Readlink("/proc/self/fd/" + entry.Name()); err == nil {
			files = append(files, entry.Name()+"="+target)
		}
	}
	return files
}
