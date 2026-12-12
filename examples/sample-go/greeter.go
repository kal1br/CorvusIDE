package main

import "strings"

// Greet returns a friendly greeting for name.
// Try renaming this function to exercise LSP rename.
func Greet(name string) string {
	return "Hello, " + strings.TrimSpace(name) + "!"
}
