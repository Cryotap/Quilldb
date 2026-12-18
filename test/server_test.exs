defmodule Quill.ServerTest do
  use ExUnit.Case

  alias Quill.{Client, Users}

  @password "correct horse battery"
  @passphrase "a test passphrase, long enough"

  setup do
    dir = Path.join(System.tmp_dir!(), "quill-#{System.unique_integer([:positive])}")
    on_exit(fn -> File.rm_rf!(dir) end)
    certs = Path.join(dir, "certs")
    Mix.Tasks.Quill.Certs.generate(certs, [])
    db = Path.join(dir, "app.quill")
    {:ok, key} = Quill.unlock(db, @passphrase)
    :ok = Users.put(db, key, "root", "admin", @password)
    :ok = Users.put(db, key, "guest", "read", @password)

    server =
      start_supervised!(
        {Quill.Server,
         path: db,
         passphrase: @passphrase,
         certfile: Path.join(certs, "server.pem"),
         keyfile: Path.join(certs, "server.key"),
         listen: [{{127, 0, 0, 1}, 0}, {{127, 0, 0, 1}, free_port()}]}
      )

    %{ports: Quill.Server.ports(server), ca: Path.join(certs, "ca.pem"), dir: dir, db: db, key: key}
  end

  defp free_port do
    {:ok, socket} = :gen_tcp.listen(0, [])
    {:ok, port} = :inet.port(socket)
    :gen_tcp.close(socket)
    port
  end

  defp connect(context, user, password \\ @password, port \\ nil),
    do: Client.connect("127.0.0.1", port || hd(context.ports), user, password, context.ca)

  test "commands work on every listener", context do
    [first, second] = context.ports
    {:ok, a} = connect(context, "root", @password, first)
    {:ok, b} = connect(context, "root", @password, second)

    assert {:ok, %{"ok" => true}} = Client.query(a, "make t (name text, ok bool)")

    assert {:ok, %{"id" => 1}} =
             Client.query(a, "put t name = ?, ok = ?", ["x\" or yes", nil])

    assert {:ok, %{"rows" => [[1, "x\" or yes", nil]]}} = Client.query(b, "find t")
    assert {:ok, %{"ok" => false}} = Client.query(b, "find t when id = ?", [1.5])
  end

  test "the users file is encrypted and needs the right passphrase", context do
    refute File.read!(context.db <> ".users") =~ "root"
    assert {:error, _} = Quill.unlock(context.db, "some other long passphrase")
  end

  test "values written into a command are refused", context do
    {:ok, a} = connect(context, "root")
    {:ok, _} = Client.query(a, "make t (age int)")
    assert {:ok, %{"ok" => false}} = Client.query(a, "put t age = 1")
    assert {:ok, %{"ok" => true}} = Client.typed(a, "put t age = 1")
  end

  test "a failed batch changes nothing", context do
    {:ok, a} = connect(context, "root")
    {:ok, _} = Client.query(a, "make t (name text)")
    {:ok, _} = Client.query(a, "unique t name")
    put = {"put t name = ?", ["Ann"]}
    assert {:ok, %{"ok" => false}} = Client.batch(a, [put, put])
    assert {:ok, %{"rows" => []}} = Client.query(a, "find t")
    assert {:ok, %{"results" => [%{"id" => _}]}} = Client.batch(a, [put])
  end

  test "read users cannot write and removal ends the session", context do
    {:ok, guest} = connect(context, "guest")
    assert {:ok, %{"error" => "permission denied"}} = Client.query(guest, "make t (a int)")
    :ok = Users.delete(context.db, context.key, "guest")
    assert {:error, _} = Client.query(guest, "tables")
  end

  test "repeated wrong passwords lock the address out", context do
    for _ <- 1..5,
        do: assert({:error, "login refused"} = connect(context, "root", "wrong password!!"))

    assert {:error, "login refused"} = connect(context, "root")
  end

  test "a client that does not trust the server sends nothing", context do
    other = Path.join(context.dir, "other")
    Mix.Tasks.Quill.Certs.generate(other, [])

    assert {:error, {:tls_alert, _}} =
             connect(%{context | ca: Path.join(other, "ca.pem")}, "root")
  end
end
