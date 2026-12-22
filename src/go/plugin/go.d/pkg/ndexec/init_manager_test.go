// SPDX-License-Identifier: GPL-3.0-or-later

package ndexec

import (
	"go/ast"
	"go/parser"
	"go/token"
	"path/filepath"
	"testing"

	"github.com/stretchr/testify/assert"
	"github.com/stretchr/testify/require"
)

// Whatever a plugin starts before InitManager inherits its capabilities.
func TestPluginsCallInitManagerFirst(t *testing.T) {
	exempt := map[string]string{
		"ebpfplugin":         "built with cgo",
		"ibmdplugin":         "built with cgo",
		"scriptsdplugin":     "gets no capabilities; the user's checks keep those the user gives the service",
		"snmptrapprofilegen": "a build tool, not a plugin",
	}
	mains, err := filepath.Glob("../../../../cmd/*/main.go")
	require.NoError(t, err)
	require.Greater(t, len(mains), len(exempt))
	for _, path := range mains {
		name := filepath.Base(filepath.Dir(path))
		t.Run(name, func(t *testing.T) {
			if reason, ok := exempt[name]; ok {
				t.Skip(reason)
			}
			file, err := parser.ParseFile(token.NewFileSet(), path, nil, 0)
			require.NoError(t, err)
			assert.True(t, startsWithInitManager(file), "%s: main must begin with ndexec.InitManager()", path)
		})
	}
}

func startsWithInitManager(file *ast.File) bool {
	for _, decl := range file.Decls {
		fn, ok := decl.(*ast.FuncDecl)
		if !ok || fn.Name.Name != "main" || len(fn.Body.List) == 0 {
			continue
		}
		assign, ok := fn.Body.List[0].(*ast.AssignStmt)
		if !ok || len(assign.Rhs) != 1 {
			return false
		}
		call, ok := assign.Rhs[0].(*ast.CallExpr)
		if !ok {
			return false
		}
		fun, ok := call.Fun.(*ast.SelectorExpr)
		return ok && fun.Sel.Name == "InitManager"
	}
	return false
}
