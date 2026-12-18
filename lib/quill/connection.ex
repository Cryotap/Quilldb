defmodule Quill.Connection do
  @moduledoc false
  require Logger

  @handshake_ms 5_000
  @login_ms 5_000
  @idle_ms 300_000

  def serve(socket, ip, %{db: db, path: path, key: key}) do
    with {:ok, tls} <- :ssl.handshake(socket, @handshake_ms),
         {:ok, name, record} <- login(tls, ip, path, key),
         :ok <- :ssl.setopts(tls, packet_size: 32 * 1024 * 1024) do
      loop(tls, db, {path, key}, name, record)
    end
  end

  defp login(tls, ip, path, key) do
    with {:ok, packet} <- :ssl.recv(tls, 0, @login_ms),
         {:ok, %{"user" => name, "password" => password}}
         when is_binary(name) and is_binary(password) and byte_size(password) <= 1024 <-
           JSON.decode(packet),
         :ok <- Quill.Guard.attempt(ip),
         {:ok, record} <- Quill.Users.verify(path, key, name, password) do
      Quill.Guard.success(ip)
      reply(tls, %{ok: true})
      {:ok, name, record}
    else
      _ ->
        Logger.warning("quill: refused login from #{:inet.ntoa(ip)}")
        reply(tls, %{ok: false, error: "login refused"})
        :ssl.close(tls)
    end
  end

  defp loop(tls, db, {path, key} = store, name, {role, _, _} = record) do
    with {:ok, packet} <- :ssl.recv(tls, 0, @idle_ms),
         # A removed user or changed password ends the session at once.
         ^record <- Quill.Users.lookup(path, key, name),
         :ok <- reply(tls, answer(db, packet, role)) do
      loop(tls, db, store, name, record)
    else
      _ -> :ssl.close(tls)
    end
  end

  defp answer(db, packet, role) do
    case JSON.decode(packet) do
      {:ok, %{"q" => q, "p" => p} = request} when is_binary(q) and is_list(p) ->
        # A separate field, so text inside the command cannot switch this on.
        typed = request["typed"] == true

        case Quill.Native.run(db, q, p, role, typed) do
          {:ok, result} -> encode(result)
          {:error, message} -> %{ok: false, error: message}
        end

      {:ok, %{"batch" => batch}} when is_list(batch) ->
        transaction(db, batch, role)

      _ ->
        %{ok: false, error: "bad request"}
    end
  end

  defp transaction(db, batch, role) do
    if Enum.all?(batch, &match?(%{"q" => q, "p" => p} when is_binary(q) and is_list(p), &1)) do
      commands = Enum.map(batch, &{&1["q"], &1["p"]})

      case Quill.batch(db, commands, role) do
        {:ok, results} -> %{ok: true, results: Enum.map(results, &encode/1)}
        {:error, message} -> %{ok: false, error: message}
      end
    else
      %{ok: false, error: "bad request"}
    end
  end

  defp encode({:done, count}), do: %{ok: true, count: count}
  defp encode({:added, id}), do: %{ok: true, id: id}
  defp encode({:rows, columns, rows}), do: %{ok: true, columns: columns, rows: rows}

  defp reply(tls, message), do: :ssl.send(tls, JSON.encode!(message))
end
