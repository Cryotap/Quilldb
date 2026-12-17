defmodule Mix.Tasks.Quill.Shell do
  @shortdoc "Interactive client: mix quill.shell USER [HOST] [PORT]"
  use Mix.Task

  @impl true
  def run([user | rest]) do
    Mix.Task.run("app.start")
    host = Enum.at(rest, 0, "127.0.0.1")
    port = String.to_integer(Enum.at(rest, 1, "7878"))
    password = System.get_env("QUILL_PASSWORD") || Mix.raise("set QUILL_PASSWORD")

    case Quill.Client.connect(host, port, user, password, "certs/ca.pem") do
      {:ok, socket} -> loop(socket)
      {:error, reason} -> Mix.raise("cannot connect: #{inspect(reason)}")
    end
  end

  def run(_), do: Mix.raise("usage: mix quill.shell USER [HOST] [PORT]")

  defp loop(socket) do
    case IO.gets("quill> ") do
      line when is_binary(line) ->
        case String.trim(line) do
          "quit" -> Quill.Client.close(socket)
          "" -> loop(socket)
          command ->
            case Quill.Client.typed(socket, command) do
              {:ok, reply} ->
                IO.puts(JSON.encode!(reply))
                loop(socket)

              {:error, reason} ->
                Mix.shell().error("connection lost: #{inspect(reason)}")
            end
        end

      _ ->
        Quill.Client.close(socket)
    end
  end
end
