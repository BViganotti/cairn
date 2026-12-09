# PostgreSQL wire subset

The pgwire listener is loopback-only and disabled unless `--pg-port` is supplied
(the Studio supervisor starts it on an ephemeral port). There is no password: the
server trusts local `127.0.0.1` clients. Do not expose this listener.

## Supported

- startup protocol 3.0, including the SSLRequest probe (answered `N`);
- AuthenticationOk, ParameterStatus, BackendKeyData, ReadyForQuery;
- simple Query (`Q`) with one or more statements separated by semicolons;
- RowDescription, DataRow (text format), CommandComplete, EmptyQueryResponse;
- ErrorResponse with SQLSTATE `42601` for protocol/query errors;
- Terminate (`X`).

Data type OIDs: `INT` 23, `TEXT` 25, `BOOL` 16, `FLOAT` 701. NULL is `-1` length.
Transaction status in ReadyForQuery is `T` inside an explicit transaction and `I`
otherwise.

## Not supported

Extended query protocol (`Parse`/`Bind`/`Describe`/`Execute`), prepared
statements, binary result formats, COPY, notices, cancellation, SSL, SCRAM or any
password authentication, replication, and multiple result sets from one query.
`psql` can connect and run simple statements; it cannot use its extended-protocol
features against this subset.

The HTTP/JSON API is the product surface; pgwire is a compatibility convenience.
