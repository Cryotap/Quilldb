defmodule Quill.Client do
  @moduledoc "Verifies the server certificate before sending the password."

  @timeout 10_000

  def connect(host, port, user, password, cacertfile) do
    name = String.to_charlist(host)

    address =
      case :inet.parse_address(name) do
        {:ok, ip} -> ip
        _ -> name
      end

    options = [
      :binary,
      packet: 4,
      active: false,
      versions: [:"tlsv1.3"],
      verify: :verify_peer,
      cacertfile: cacertfile,
      server_name_indication: name
    ]

    with {:ok, socket} <- :ssl.connect(address, port, options, @timeout),
         {:ok, %{"ok" => true}} <- call(socket, %{user: user, password: password}) do
      {:ok, socket}
    else
      {:ok, %{"error" => message}} -> {:error, message}
      error -> error
    end
  end

  @doc "Safe for applications: every value must be a `?` parameter."
  def query(socket, command, params \\ []), do: call(socket, %{q: command, p: params})

  @doc "Runs `[{command, params}]` as one all-or-nothing transaction."
  def batch(socket, commands),
    do: call(socket, %{batch: for({q, p} <- commands, do: %{q: q, p: p})})

  @doc "For commands a person types. Never build `command` from untrusted input."
  def typed(socket, command), do: call(socket, %{q: command, p: [], typed: true})

  def close(socket), do: :ssl.close(socket)

  defp call(socket, message) do
    with :ok <- :ssl.send(socket, JSON.encode!(message)),
         {:ok, reply} <- :ssl.recv(socket, 0, @timeout) do
      JSON.decode(reply)
    end
  end
end
