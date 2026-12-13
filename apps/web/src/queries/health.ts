import { useQuery } from "@tanstack/react-query";
import { ApiError, errorMessage, exchangeBrowserTicket, get } from "@/api/client";

export function useHealth() {
  return useQuery({
    queryKey: ["health"],
    queryFn: async ({ signal }) => {
      const ticketError = await exchangeBrowserTicket().then(() => undefined, errorMessage);
      try {
        return await get<{ version: string }>("/service/status", signal);
      } catch (error) {
        if (error instanceof ApiError && error.status === 401 && ticketError) {
          throw new ApiError(401, "auth_required", ticketError);
        }
        throw error;
      }
    },
    retry: false,
    staleTime: 30_000,
  });
}
