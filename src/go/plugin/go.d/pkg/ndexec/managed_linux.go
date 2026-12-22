// SPDX-License-Identifier: GPL-3.0-or-later

package ndexec

import (
	"context"
	"errors"
	"fmt"
	"syscall"

	"github.com/netdata/netdata/go/plugins/pkg/ndmanager"
)

// manager is nil unless nd-manager started this process with a channel to it.
var manager *ndmanager.Client

// InitManager takes the channel to nd-manager, if this process inherited one. Call it once, first thing in main: until
// then, programs this process starts would inherit the channel and the ambient capabilities nd-manager granted.
//
// An error leaves the process usable: either there is no channel, and nothing is managed, or this binary was built with
// cgo and cannot keep its capabilities from the programs it starts itself.
func InitManager() error {
	client, err := ndmanager.FromEnv()
	if err != nil {
		return err
	}
	if client == nil {
		return nil
	}
	manager = client
	if err := ndmanager.KeepCapabilitiesPrivate(); err != nil {
		return fmt.Errorf("programs started by this process inherit its capabilities: %w", err)
	}
	return nil
}

// Managed reports whether nd-manager starts the named program for this process. The program then MUST be started
// through StartManagedProcess or RunManaged, which fail when nd-manager does: started directly, it has no privileges.
func Managed(program string) bool { return manager.Offers(program) }

// SetManagerForTests replaces the channel to nd-manager. It returns a function that restores the previous one. It sets
// process-wide state, so tests using it MUST NOT run in parallel.
func SetManagerForTests(client *ndmanager.Client) func() {
	previous := manager
	manager = client
	return func() { manager = previous }
}

// managedProcess is the handle of a program that nd-manager runs. nd-manager signals and reaps it.
type managedProcess struct{ *ndmanager.Process }

// requestManaged asks nd-manager for a program and does not wait for the answer. If the program is refused, that is
// what reap reports.
func requestManaged(ctx context.Context, opts ProcessOptions, program string, args []string) (managedProcess, error) {
	p, err := manager.Start(ctx, ndmanager.Request{
		Program:    program,
		Args:       args,
		Stdin:      opts.Stdin,
		Stdout:     opts.Stdout,
		Stderr:     opts.Stderr,
		ExtraFiles: opts.extraFiles,
	})
	return managedProcess{p}, err
}

func (p managedProcess) observeExit() error { <-p.Done(); return nil }
func (p managedProcess) terminate() error   { p.Stop(); return nil }
func (p managedProcess) release() error     { return nil }
func (p managedProcess) reap() error {
	status, err := p.Wait()
	if err != nil {
		return err
	}
	if status != 0 {
		return managedExitError{status}
	}
	return nil
}

// startManagedProcess starts a program through nd-manager. With awaitStart it returns only once the program runs;
// otherwise Wait reports a start that failed.
func startManagedProcess(
	ctx context.Context,
	opts ProcessOptions,
	program string,
	args []string,
	awaitStart bool,
) (*Process, error) {
	if ctx == nil {
		ctx = context.Background()
	}
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	opts, closeNull, err := opts.withNullDevice()
	if err != nil {
		return nil, err
	}
	defer closeNull()
	handle, err := requestManaged(ctx, opts, program, args)
	if err != nil {
		return nil, err
	}
	p := ownProcess(ctx, handle)
	if awaitStart {
		// Nothing is left to stop on an error: the end of ctx stops the program, and so does a failed start.
		if err := handle.Started(ctx); err != nil {
			return nil, err
		}
	}
	return p, nil
}

func managedStartRefused(err error) bool {
	_, refused := errors.AsType[*ndmanager.RefusedError](err)
	return refused
}

// managedExitError is what exec.ExitError is for a child of this process. That one cannot be made from a wait status.
type managedExitError struct{ status syscall.WaitStatus }

func (e managedExitError) ExitCode() int { return e.status.ExitStatus() }

// Sys returns the syscall.WaitStatus, as os.ProcessState does.
func (e managedExitError) Sys() any { return e.status }

func (e managedExitError) Error() string {
	if e.status.Exited() {
		return fmt.Sprintf("exit status %d", e.status.ExitStatus())
	}
	text := "signal: " + e.status.Signal().String()
	if e.status.CoreDump() {
		text += " (core dumped)"
	}
	return text
}
