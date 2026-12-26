<#
.SYNOPSIS
  Read generic credentials from Windows Credential Manager via Win32 CredReadW.

.DESCRIPTION
  Reads credential target names (one per line) from stdin so secret names and
  values never appear on process command lines, and prints a JSON object
  {"secrets": {"KEY": "VALUE"}} on stdout.
#>
Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
using System.Text;

public static class GwshellWinCred {
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    public struct CREDENTIAL {
        public uint Flags;
        public uint Type;
        public string TargetName;
        public string Comment;
        public long LastWritten;
        public uint CredentialBlobSize;
        public IntPtr CredentialBlob;
        public uint Persist;
        public uint AttributeCount;
        public IntPtr Attributes;
        public string TargetAlias;
        public string UserName;
    }

    [DllImport("advapi32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    private static extern bool CredReadW(string target, uint type, uint reservedFlag, out IntPtr credentialPtr);

    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern bool CredFree(IntPtr cred);

    public static string ReadGeneric(string target) {
        IntPtr ptr;
        if (!CredReadW(target, 1, 0, out ptr)) {
            return null;
        }
        try {
            var cred = Marshal.PtrToStructure<CREDENTIAL>(ptr);
            if (cred.CredentialBlob == IntPtr.Zero || cred.CredentialBlobSize == 0) {
                return null;
            }
            var bytes = new byte[cred.CredentialBlobSize];
            Marshal.Copy(cred.CredentialBlob, bytes, 0, bytes.Length);
            return Encoding.UTF8.GetString(bytes).TrimEnd('\0');
        } finally {
            CredFree(ptr);
        }
    }
}
"@

$secrets = @{}
$inputText = [Console]::In.ReadToEnd()
foreach ($rawLine in ($inputText -split "`r?`n")) {
    $key = $rawLine.Trim()
    if (-not $key) { continue }
    if ($key -notmatch '^[A-Z_][A-Z0-9_]*$') { continue }
    $val = [GwshellWinCred]::ReadGeneric("gwshell/$key")
    if (-not $val) {
        $val = [GwshellWinCred]::ReadGeneric($key)
    }
    if ($val) {
        $secrets[$key] = $val
    }
}

$output = @{ secrets = $secrets } | ConvertTo-Json -Compress
[Console]::Out.WriteLine($output)
