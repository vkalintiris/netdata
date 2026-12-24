// SPDX-License-Identifier: GPL-3.0-or-later

//go:build !linux

package main

import "github.com/netdata/netdata/go/plugins/pkg/funcapi"

func processFunctions(string) []funcapi.ProcessFunctionProvider { return nil }
