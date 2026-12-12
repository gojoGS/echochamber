# echochamber

EchoChamber is a native client of the OpenCode harness.

## Project details

```
./opencode-sdk/             # client for the OpenCode server API
./echo-sdk/                 # wrapper and utility functions for working with Opencode server API
./echochamber-desktop/      # OpenCode GUI client 
```

We build against [the official Opencode server API](https://opencode.ai/docs/build/api) 


## opencode-sdk

A 1:1 port of the OpenCode server API. Types and methods should mirror the API spec.

## echo-sdk

Convenience code, higher level concepts, that the `opencode-sdk` won't or can't express. Toolkit for building the gui client.
