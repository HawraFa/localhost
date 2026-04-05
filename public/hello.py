#!/usr/bin/env python3
import os
import sys

body = sys.stdin.read()
print("Content-Type: text/plain; charset=utf-8")
print()
print("CGI ok")
print(f"REQUEST_METHOD={os.environ.get('REQUEST_METHOD', '')}")
print(f"PATH_INFO={os.environ.get('PATH_INFO', '')}")
print(f"QUERY_STRING={os.environ.get('QUERY_STRING', '')}")
print(f"BODY={body}")
